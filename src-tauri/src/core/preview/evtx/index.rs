//! Indexing an event log: every record's place and `System` values, chunk by
//! chunk, and reading records back by their place.

use std::sync::Arc;

use anyhow::{Context, Result};
use evtx::{EvtxChunkData, EvtxRecord, ParserSettings};
use rayon::prelude::*;

use super::xml::{self, Element};
use crate::core::common::error::Failure;
use crate::core::preview::filetime;

pub(super) const FILE_HEADER_SIZE: usize = 4096;
pub(super) const CHUNK_SIZE: usize = 65536;
const RECORD_HEADER_SIZE: u64 = 24;

/// Set on an [`Entry`] carved from a chunk's unallocated space.
pub(super) const RECOVERED: u8 = 1;
/// Set on an [`Entry`] whose record evtx read but could not render.
pub(super) const UNRENDERED: u8 = 2;

/// `Entry::provider` / `Entry::time` when the record has none.
pub(super) const NO_PROVIDER: u32 = u32::MAX;
pub(super) const NO_TIME: i64 = i64::MIN;

/// One record: where it is and the `System` values the filters use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub chunk: u32,
    /// Offset of the record's BinXML in its chunk.
    pub binxml_offset: u32,
    pub record_id: u64,
    /// FILETIME of `TimeCreated`, or of the record header without one.
    pub time: i64,
    pub event_id: Option<u32>,
    pub level: Option<u8>,
    pub keywords: u64,
    /// Index into the log's provider names, or [`NO_PROVIDER`].
    pub provider: u32,
    pub flags: u8,
}

impl Entry {
    pub(super) fn recovered(&self) -> bool {
        self.flags & RECOVERED != 0
    }

    pub(super) fn rendered(&self) -> bool {
        self.flags & UNRENDERED == 0
    }

    /// The record's offset in the file.
    pub(super) fn file_offset(&self) -> u64 {
        chunk_start(self.chunk as usize) as u64 + u64::from(self.binxml_offset) - RECORD_HEADER_SIZE
    }
}

pub(super) fn chunk_start(chunk: usize) -> usize {
    FILE_HEADER_SIZE + chunk * CHUNK_SIZE
}

/// The chunk slots of a file of `len` bytes, the last one possibly partial.
pub(super) fn chunk_slots(len: usize) -> usize {
    len.saturating_sub(FILE_HEADER_SIZE).div_ceil(CHUNK_SIZE)
}

/// What indexing one chunk found.
#[derive(Debug, Default)]
pub(super) struct ChunkIndex {
    /// Entries with their provider names, interned once all chunks are in.
    pub entries: Vec<(Entry, Option<String>)>,
    pub warnings: Vec<String>,
    /// Records evtx could not read at all.
    pub failed: u64,
    pub state: ChunkState,
    pub computers: Vec<String>,
    pub channels: Vec<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChunkState {
    /// Zero-filled: never used, or cleared.
    #[default]
    Empty,
    Valid,
    /// Not a chunk at all.
    Invalid,
}

fn chunk_bytes(bytes: &[u8], chunk: usize) -> &[u8] {
    let start = chunk_start(chunk).min(bytes.len());
    let end = (start + CHUNK_SIZE).min(bytes.len());
    &bytes[start..end]
}

/// A chunk read from the file, and how many of its bytes the file holds.
pub(super) struct LoadedChunk {
    pub data: EvtxChunkData,
    /// Less than [`CHUNK_SIZE`] for a file cut inside its last chunk.
    pub present: usize,
}

/// Whether the `present` bytes of a chunk hold all of the record whose BinXML
/// starts at `binxml_offset` and is `binxml_size` bytes long (and is followed
/// by a copy of the record size).
fn record_present(present: usize, binxml_offset: u64, binxml_size: u32) -> bool {
    binxml_offset + u64::from(binxml_size) + 4 <= present as u64
}

/// Parses chunk `chunk` of the file, or says why it cannot be read. A chunk
/// the file cuts short is padded with zeroes, which evtx reads as free space;
/// [`record_present`] tells which records the cut damaged.
pub(super) fn load_chunk(bytes: &[u8], chunk: usize) -> Result<Option<LoadedChunk>> {
    let present = chunk_bytes(bytes, chunk);
    if present.iter().all(|byte| *byte == 0) {
        return Ok(None);
    }
    let mut data = present.to_vec();
    data.resize(CHUNK_SIZE, 0);
    let data = EvtxChunkData::new(data, false)?;
    Ok(Some(LoadedChunk {
        data,
        present: present.len(),
    }))
}

/// Settings for reading records: carved records too, compact or indented XML.
pub(super) fn settings(indent: bool) -> Arc<ParserSettings> {
    Arc::new(
        ParserSettings::new()
            .recover_records(true)
            .validate_checksums(false)
            .indent(indent),
    )
}

/// Renders a record and reads its XML back.
pub(super) fn render(record: EvtxRecord<'_>) -> Result<(String, Element)> {
    let xml = record
        .into_xml()
        .context(Failure::corrupt("事件记录无法渲染"))?
        .data;
    let event = xml::parse(&xml)?;
    Ok((xml, event))
}

/// An entry's time as ISO text.
pub(super) fn iso_time(ticks: i64) -> Option<String> {
    (ticks != NO_TIME).then(|| filetime::iso(ticks)).flatten()
}

fn index_chunk(bytes: &[u8], chunk: usize, settings: &Arc<ParserSettings>) -> ChunkIndex {
    let mut index = ChunkIndex::default();
    let number = chunk + 1;
    let raw_len = chunk_bytes(bytes, chunk).len();
    let mut loaded = match load_chunk(bytes, chunk) {
        Ok(Some(loaded)) => loaded,
        Ok(None) => return index,
        Err(error) => {
            index.state = ChunkState::Invalid;
            index
                .warnings
                .push(format!("第 {number} 块无法读取：{error:#}"));
            return index;
        }
    };
    index.state = ChunkState::Valid;
    if raw_len < CHUNK_SIZE {
        index.warnings.push(format!(
            "第 {number} 块不完整（{raw_len} / {CHUNK_SIZE} 字节）"
        ));
    } else {
        if !loaded.data.validate_header_checksum() {
            index.warnings.push(format!("第 {number} 块头部校验和不符"));
        }
        if !loaded.data.validate_data_checksum() {
            index
                .warnings
                .push(format!("第 {number} 块记录区校验和不符"));
        }
    }
    let present = loaded.present;
    let mut parsed = match loaded.data.parse(Arc::clone(settings)) {
        Ok(parsed) => parsed,
        Err(error) => {
            index
                .warnings
                .push(format!("第 {number} 块无法解析：{error}"));
            return index;
        }
    };
    for record in parsed.iter() {
        let record = match record {
            Ok(record) => record,
            Err(error) => {
                index.failed += 1;
                index.warnings.push(format!("第 {number} 块：{error}"));
                continue;
            }
        };
        let mut entry = Entry {
            chunk: chunk as u32,
            binxml_offset: u32::try_from(record.binxml_offset).unwrap_or(u32::MAX),
            record_id: record.event_record_id,
            time: filetime::ticks_of(&record.timestamp).unwrap_or(NO_TIME),
            event_id: None,
            level: None,
            keywords: 0,
            provider: NO_PROVIDER,
            flags: if record.recovered { RECOVERED } else { 0 },
        };
        let record_id = record.event_record_id;
        if !record_present(present, record.binxml_offset, record.binxml_size) {
            entry.flags |= UNRENDERED;
            index
                .warnings
                .push(format!("第 {number} 块记录 {record_id} 被文件末尾截断"));
            index.entries.push((entry, None));
            continue;
        }
        let provider = match render(record) {
            Ok((_, event)) => {
                let summary = xml::system_summary(&event);
                entry.event_id = summary.event_id;
                entry.level = summary.level;
                entry.keywords = summary.keywords.unwrap_or(0);
                if let Some(record_id) = summary.record_id {
                    entry.record_id = record_id;
                }
                if let Some(time) = summary
                    .time_created
                    .as_deref()
                    .and_then(filetime::parse_iso)
                {
                    entry.time = time;
                }
                if let Some(system) = event.child("System") {
                    for (name, list) in [
                        ("Computer", &mut index.computers),
                        ("Channel", &mut index.channels),
                    ] {
                        if let Some(value) = system.child(name).map(Element::text) {
                            if !value.is_empty() && !list.contains(&value) && list.len() < 16 {
                                list.push(value);
                            }
                        }
                    }
                }
                summary.provider
            }
            Err(error) => {
                entry.flags |= UNRENDERED;
                index
                    .warnings
                    .push(format!("第 {number} 块记录 {record_id}：{error:#}"));
                None
            }
        };
        index.entries.push((entry, provider));
    }
    index
}

/// Indexes every chunk of the file in parallel; the results come back in
/// chunk order.
pub(super) fn index_chunks(bytes: &[u8]) -> Vec<ChunkIndex> {
    let settings = settings(false);
    (0..chunk_slots(bytes.len()))
        .into_par_iter()
        .map(|chunk| index_chunk(bytes, chunk, &settings))
        .collect()
}

/// Runs `visit` on the records at `offsets` (BinXML offsets, any order) of one
/// chunk, as evtx yields them.
pub(super) fn visit_records(
    bytes: &[u8],
    chunk: usize,
    offsets: &[u32],
    settings: &Arc<ParserSettings>,
    mut visit: impl FnMut(u32, EvtxRecord<'_>),
) -> Result<()> {
    let Some(mut loaded) = load_chunk(bytes, chunk)? else {
        return Ok(());
    };
    let present = loaded.present;
    let mut parsed = loaded.data.parse(Arc::clone(settings))?;
    let mut wanted: Vec<u32> = offsets.to_vec();
    wanted.sort_unstable();
    let mut remaining = wanted.len();
    for record in parsed.iter() {
        if remaining == 0 {
            break;
        }
        let Ok(record) = record else {
            continue;
        };
        let Ok(offset) = u32::try_from(record.binxml_offset) else {
            continue;
        };
        if record_present(present, record.binxml_offset, record.binxml_size)
            && wanted.binary_search(&offset).is_ok()
        {
            remaining -= 1;
            visit(offset, record);
        }
    }
    Ok(())
}
