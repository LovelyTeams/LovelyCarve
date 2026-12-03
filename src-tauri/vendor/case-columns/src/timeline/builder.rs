//! Collecting events and laying them out as a segment.

use std::collections::HashMap;
use std::path::Path;

use super::{section, EventFields, KIND, MAX_ROWS};
use crate::columns::{
    i64_section, ranks, times_sections, uint_section, SparseBuilder, StringsBuilder,
};
use crate::error::ColumnError;
use crate::file::{self, Section};
use crate::split::{sparse_sections, SplitBuilder};
use crate::timeline::Segment;

/// One distinct (`from_app`, `data_type`, `tl_flag`, `tid`).
struct ClassValue {
    from_app: Box<str>,
    data_type: i32,
    tl_flag: Box<str>,
    tid: Box<str>,
}

/// Collects events in any order; [`Self::finish`] sorts them by time.
pub struct SegmentBuilder {
    meta: Vec<u8>,
    times: Vec<i64>,
    /// Class key (data type, then each text with its length) → id.
    class_ids: HashMap<Box<[u8]>, u32>,
    classes: Vec<ClassValue>,
    class_of: Vec<u32>,
    /// Reused to build a class key without allocating.
    key: Vec<u8>,
    /// Arrival indexes of the deleted events.
    deleted: Vec<u32>,
    oids: SplitBuilder,
    contents: SplitBuilder,
    extras: SparseBuilder,
}

impl SegmentBuilder {
    /// A builder whose segment will carry `meta`.
    pub fn new(meta: Vec<u8>) -> Self {
        Self {
            meta,
            times: Vec::new(),
            class_ids: HashMap::new(),
            classes: Vec::new(),
            class_of: Vec::new(),
            key: Vec::new(),
            deleted: Vec::new(),
            oids: SplitBuilder::new(b':'),
            contents: SplitBuilder::new(b'/'),
            extras: SparseBuilder::default(),
        }
    }

    /// Events collected so far.
    pub fn len(&self) -> usize {
        self.times.len()
    }

    pub fn is_empty(&self) -> bool {
        self.times.is_empty()
    }

    fn class_id(&mut self, event: &EventFields<'_>) -> Result<u32, ColumnError> {
        // Each text is length-prefixed, so no two classes share a key.
        self.key.clear();
        self.key.extend_from_slice(&event.data_type.to_le_bytes());
        for part in [event.from_app, event.tl_flag, event.tid] {
            self.key
                .extend_from_slice(&(part.len() as u64).to_le_bytes());
            self.key.extend_from_slice(part.as_bytes());
        }
        if let Some(&id) = self.class_ids.get(self.key.as_slice()) {
            return Ok(id);
        }
        let id = u32::try_from(self.classes.len())
            .map_err(|_| ColumnError::TooLarge("more than 2^32 event classes"))?;
        self.class_ids.insert(self.key.as_slice().into(), id);
        self.classes.push(ClassValue {
            from_app: event.from_app.into(),
            data_type: event.data_type,
            tl_flag: event.tl_flag.into(),
            tid: event.tid.into(),
        });
        Ok(id)
    }

    /// Adds one event.
    pub fn push(&mut self, event: &EventFields<'_>) -> Result<(), ColumnError> {
        if self.times.len() >= MAX_ROWS {
            return Err(ColumnError::TooLarge("more events than one segment holds"));
        }
        let arrival = self.times.len() as u32;
        let class = self.class_id(event)?;
        self.oids.push(event.oid)?;
        self.contents.push(event.content)?;
        self.times.push(event.time);
        self.class_of.push(class);
        if event.deleted {
            self.deleted.push(arrival);
        }
        self.extras.push(arrival, event.extra);
        Ok(())
    }

    /// Sorts the events by time (ties in arrival order) and lays out the
    /// columns. `cancelled` is asked between phases.
    pub fn finish(self, cancelled: &dyn Fn() -> bool) -> Result<BuiltSegment, ColumnError> {
        let rows = self.times.len();
        let mut order: Vec<u32> = (0..rows as u32).collect();
        order.sort_unstable_by_key(|&arrival| (self.times[arrival as usize], arrival));
        if cancelled() {
            return Err(ColumnError::Cancelled);
        }
        let rank = ranks(&order);
        let times: Vec<i64> = order
            .iter()
            .map(|&arrival| self.times[arrival as usize])
            .collect();
        let mut sections = vec![
            Section {
                id: section::META,
                element: 1,
                bytes: self.meta,
            },
            uint_section(
                section::CLASS,
                order
                    .iter()
                    .map(|&arrival| u64::from(self.class_of[arrival as usize])),
            ),
        ];
        sections.extend(times_sections(section::TIME.0, section::TIME.1, &times));
        let mut class_rows = vec![0u64; self.classes.len()];
        for &class in &self.class_of {
            class_rows[class as usize] += 1;
        }
        let (mut apps, mut flags, mut tasks) = (
            StringsBuilder::default(),
            StringsBuilder::default(),
            StringsBuilder::default(),
        );
        for class in &self.classes {
            apps.push(class.from_app.as_bytes());
            flags.push(class.tl_flag.as_bytes());
            tasks.push(class.tid.as_bytes());
        }
        sections.extend(apps.into_sections(section::CLASS_APP_OFFSETS, section::CLASS_APP_BYTES));
        sections.push(i64_section(
            section::CLASS_TYPE,
            self.classes.iter().map(|class| i64::from(class.data_type)),
        ));
        sections
            .extend(flags.into_sections(section::CLASS_FLAG_OFFSETS, section::CLASS_FLAG_BYTES));
        sections
            .extend(tasks.into_sections(section::CLASS_TASK_OFFSETS, section::CLASS_TASK_BYTES));
        sections.push(uint_section(
            section::CLASS_ROWS,
            class_rows.iter().copied(),
        ));
        let mut deleted: Vec<u64> = self
            .deleted
            .iter()
            .map(|&arrival| u64::from(rank[arrival as usize]))
            .collect();
        deleted.sort_unstable();
        sections.push(uint_section(section::DELETED, deleted.iter().copied()));
        if cancelled() {
            return Err(ColumnError::Cancelled);
        }
        sections.extend(self.oids.into_sections(section::OID, &order)?);
        sections.extend(self.contents.into_sections(section::CONTENT, &order)?);
        sections.extend(sparse_sections(&self.extras, section::EXTRA, &rank)?);
        Ok(BuiltSegment {
            rows: rows as u64,
            sections,
        })
    }
}

/// A laid-out segment, not yet written anywhere.
pub struct BuiltSegment {
    rows: u64,
    sections: Vec<Section>,
}

impl BuiltSegment {
    pub fn row_count(&self) -> u64 {
        self.rows
    }

    /// Writes the segment to the new file `path` and flushes it to disk.
    /// Fails when the file exists; a partly written file is left for the
    /// caller to remove. Returns the file size.
    pub fn write_to(&self, path: &Path) -> Result<u64, ColumnError> {
        file::write_file(path, &KIND, self.rows, &self.sections)
    }

    /// The bytes [`Self::write_to`] would write.
    pub fn to_bytes(&self) -> Result<Vec<u8>, ColumnError> {
        file::to_bytes(&KIND, self.rows, &self.sections)
    }

    /// The segment held in memory.
    pub fn into_segment(self) -> Result<Segment, ColumnError> {
        Segment::from_bytes(self.to_bytes()?)
    }
}
