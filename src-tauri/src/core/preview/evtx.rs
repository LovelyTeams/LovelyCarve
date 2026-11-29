//! Windows XML event logs (EVTX) in the native view. The vendored `evtx`
//! crate reads the chunks and renders each record's BinXML as XML; this module
//! indexes every record's `System` values once, then filters, orders and pages
//! the list and renders single events on demand.

mod index;
mod query;
#[cfg(test)]
mod tests;
mod xml;

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result};
use evtx::{EvtxFileHeader, HeaderFlags};
use parking_lot::Mutex;
use rayon::prelude::*;
use serde::Serialize;

use crate::core::common::error::Failure;
use index::{Entry, NO_PROVIDER};
use query::ParsedQuery;
pub use query::{EvtxLevelClass, EvtxOrder, EvtxQuery};
pub use xml::EvtxField;

/// Rows one page may hold.
pub const MAX_PAGE_ROWS: usize = 1000;
/// Warnings a digest lists; the rest are only counted.
const MAX_WARNINGS: usize = 200;
/// Length of a row's summary of its data fields.
const SUMMARY_CHARS: usize = 300;
/// Event IDs a digest lists with their counts, most frequent first.
const MAX_EVENT_IDS: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvtxCount {
    pub name: String,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvtxLevelCount {
    pub level: EvtxLevelClass,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvtxIdCount {
    pub event_id: u32,
    pub count: u64,
}

/// The log as a whole: its header, what the chunks hold and the values the
/// filters offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvtxDigest {
    pub file_size: u64,
    /// Format version, `major.minor`.
    pub version: String,
    /// The log was not closed cleanly (header flag).
    pub dirty: bool,
    /// The log reached its maximum size (header flag).
    pub full: bool,
    pub header_checksum_ok: bool,
    /// Chunks the header counts, and chunks that hold a chunk header.
    pub header_chunks: u16,
    pub chunks: u64,
    pub next_record_id: u64,
    pub records: u64,
    /// Records carved from unallocated chunk space.
    pub recovered: u64,
    /// Records that could not be read or rendered.
    pub failed: u64,
    pub first_time: Option<String>,
    pub last_time: Option<String>,
    pub channels: Vec<String>,
    pub computers: Vec<String>,
    /// Providers with their record counts, most records first.
    pub providers: Vec<EvtxCount>,
    pub levels: Vec<EvtxLevelCount>,
    pub event_ids: Vec<EvtxIdCount>,
    pub warnings: Vec<String>,
    pub warning_count: u64,
}

/// One row of the event list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvtxRow {
    /// Stable position of the record in the log, for [`EvtxLog::event`].
    pub index: u32,
    pub record_id: u64,
    pub time: Option<String>,
    pub level: Option<u8>,
    pub level_class: EvtxLevelClass,
    pub event_id: Option<u32>,
    pub provider: Option<String>,
    /// The forwarded message, or the data fields as `Name=Value`, shortened.
    pub summary: String,
    pub recovered: bool,
    /// The record could not be rendered.
    pub unreadable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvtxPage {
    /// Records the query matches.
    pub total: u64,
    pub offset: u64,
    pub rows: Vec<EvtxRow>,
}

/// One event in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvtxEvent {
    pub index: u32,
    pub record_id: u64,
    /// The record's position: chunk number (from 1) and file offset.
    pub chunk: u32,
    pub file_offset: u64,
    pub time: Option<String>,
    pub recovered: bool,
    pub system: Vec<EvtxField>,
    /// `EventData`, `UserData` or the provider's own section.
    pub data_section: Option<String>,
    pub data: Vec<EvtxField>,
    pub message: Option<String>,
    pub xml: String,
}

/// An opened event log: its bytes, the index and the last query's matches.
pub struct EvtxLog {
    bytes: Arc<[u8]>,
    entries: Vec<Entry>,
    providers: Vec<String>,
    /// Entry positions by creation time, then record ID.
    chronological: Vec<u32>,
    digest: EvtxDigest,
    last_query: Mutex<Option<(ParsedQuery, Arc<Vec<u32>>)>>,
}

impl EvtxLog {
    /// Indexes every record of a whole log. A missing or foreign file header
    /// is an error; damaged chunks and records become warnings.
    pub fn open(bytes: Arc<[u8]>) -> Result<Self> {
        let header = EvtxFileHeader::from_bytes(&bytes).map_err(|error| {
            Failure::unsupported(format!("不是 Windows 事件日志（EVTX）：{error}"))
        })?;
        let chunks = index::index_chunks(&bytes);

        let mut entries = Vec::new();
        let mut providers: Vec<String> = Vec::new();
        let mut provider_ids: HashMap<String, u32> = HashMap::new();
        let mut warnings = Vec::new();
        let mut warning_count = 0u64;
        let mut failed = 0u64;
        let mut valid_chunks = 0u64;
        let mut computers: Vec<String> = Vec::new();
        let mut channels: Vec<String> = Vec::new();
        for chunk in chunks {
            if chunk.state == index::ChunkState::Valid {
                valid_chunks += 1;
            }
            failed += chunk.failed;
            warning_count += chunk.warnings.len() as u64;
            for warning in chunk.warnings {
                if warnings.len() < MAX_WARNINGS {
                    warnings.push(warning);
                }
            }
            for (source, target) in [
                (chunk.computers, &mut computers),
                (chunk.channels, &mut channels),
            ] {
                for value in source {
                    if !target.contains(&value) && target.len() < 16 {
                        target.push(value);
                    }
                }
            }
            for (mut entry, provider) in chunk.entries {
                if let Some(name) = provider {
                    let next = u32::try_from(providers.len()).unwrap_or(NO_PROVIDER);
                    entry.provider = *provider_ids.entry(name.clone()).or_insert_with(|| {
                        providers.push(name);
                        next
                    });
                }
                if !entry.rendered() {
                    failed += 1;
                }
                entries.push(entry);
            }
        }
        anyhow::ensure!(
            entries.len() <= u32::MAX as usize,
            Failure::resource_limit("事件日志记录过多")
        );

        let mut chronological: Vec<u32> = (0..entries.len() as u32).collect();
        chronological.sort_by_key(|&position| {
            let entry = &entries[position as usize];
            (entry.time, entry.record_id, position)
        });

        let digest = digest(Digested {
            file_size: bytes.len() as u64,
            header: &header,
            entries: &entries,
            chronological: &chronological,
            providers: &providers,
            chunks: valid_chunks,
            failed,
            channels,
            computers,
            warnings,
            warning_count,
        });
        Ok(Self {
            bytes,
            entries,
            providers,
            chronological,
            digest,
            last_query: Mutex::new(None),
        })
    }

    pub fn digest(&self) -> &EvtxDigest {
        &self.digest
    }

    /// A page of the records `query` matches. Text matching renders each
    /// candidate record; its result is kept for the next page of the same query.
    pub fn query(&self, query: &EvtxQuery, offset: usize, limit: usize) -> Result<EvtxPage> {
        let parsed = ParsedQuery::parse(query)?;
        let matches = self.matches(parsed)?;
        let limit = limit.clamp(1, MAX_PAGE_ROWS);
        let start = offset.min(matches.len());
        let end = start.saturating_add(limit).min(matches.len());
        let rows = self.rows(&matches[start..end])?;
        Ok(EvtxPage {
            total: matches.len() as u64,
            offset: start as u64,
            rows,
        })
    }

    /// One event in full, by its row index.
    pub fn event(&self, index: u32) -> Result<EvtxEvent> {
        let entry = *self
            .entries
            .get(index as usize)
            .context(Failure::not_found(format!("事件 {index} 不存在")))?;
        let settings = index::settings(true);
        let mut rendered = None;
        index::visit_records(
            &self.bytes,
            entry.chunk as usize,
            &[entry.binxml_offset],
            &settings,
            |_, record| rendered = Some(index::render(record)),
        )?;
        let (xml, event) =
            rendered.context(Failure::not_found(format!("事件 {index} 不在其块中")))??;
        let (data_section, data) = xml::data_fields(&event);
        Ok(EvtxEvent {
            index,
            record_id: entry.record_id,
            chunk: entry.chunk + 1,
            file_offset: entry.file_offset(),
            time: index::iso_time(entry.time),
            recovered: entry.recovered(),
            system: xml::system_fields(&event),
            data_section,
            data,
            message: xml::message(&event),
            xml,
        })
    }

    fn provider_name(&self, entry: &Entry) -> Option<&str> {
        self.providers
            .get(entry.provider as usize)
            .map(String::as_str)
    }

    /// Entry positions `query` matches, in its order.
    fn matches(&self, query: ParsedQuery) -> Result<Arc<Vec<u32>>> {
        if let Some((last, matches)) = self.last_query.lock().as_ref() {
            if *last == query {
                return Ok(Arc::clone(matches));
            }
        }
        // `Some(None)`: the log has no such provider, so nothing matches.
        let provider: Option<Option<u32>> = query.provider.as_deref().map(|name| {
            self.providers
                .iter()
                .position(|candidate| candidate.eq_ignore_ascii_case(name))
                .and_then(|position| u32::try_from(position).ok())
        });
        let mut candidates: Vec<u32> = self
            .chronological
            .iter()
            .copied()
            .filter(|&position| {
                let entry = &self.entries[position as usize];
                let provider_matches = match provider {
                    None => true,
                    Some(None) => false,
                    Some(Some(provider)) => entry.provider == provider,
                };
                provider_matches
                    && (query.levels.is_empty()
                        || query
                            .levels
                            .contains(&EvtxLevelClass::of(entry.level, entry.keywords)))
                    && query
                        .event_ids
                        .as_ref()
                        .is_none_or(|filter| filter.matches(entry.event_id))
            })
            .collect();
        if let Some(text) = query.text.as_deref() {
            candidates = self.text_matches(&candidates, text)?;
        }
        if query.order == EvtxOrder::Newest {
            candidates.reverse();
        }
        let matches = Arc::new(candidates);
        *self.last_query.lock() = Some((query, Arc::clone(&matches)));
        Ok(matches)
    }

    /// The candidates whose values contain `text` (already lowered), in their
    /// order. Records are rendered chunk by chunk, chunks in parallel.
    fn text_matches(&self, candidates: &[u32], text: &str) -> Result<Vec<u32>> {
        let mut by_chunk: HashMap<u32, Vec<u32>> = HashMap::new();
        for &position in candidates {
            let entry = &self.entries[position as usize];
            if entry.rendered() {
                by_chunk.entry(entry.chunk).or_default().push(position);
            }
        }
        let settings = index::settings(false);
        let groups: Vec<(u32, Vec<u32>)> = by_chunk.into_iter().collect();
        let found: Vec<Vec<u32>> = groups
            .par_iter()
            .map(|(chunk, positions)| -> Result<Vec<u32>> {
                let offsets: HashMap<u32, u32> = positions
                    .iter()
                    .map(|&position| (self.entries[position as usize].binxml_offset, position))
                    .collect();
                let wanted: Vec<u32> = offsets.keys().copied().collect();
                let mut hits = Vec::new();
                index::visit_records(
                    &self.bytes,
                    *chunk as usize,
                    &wanted,
                    &settings,
                    |offset, record| {
                        if let Ok((_, event)) = index::render(record) {
                            if xml::search_text(&event).to_lowercase().contains(text) {
                                if let Some(&position) = offsets.get(&offset) {
                                    hits.push(position);
                                }
                            }
                        }
                    },
                )?;
                Ok(hits)
            })
            .collect::<Result<_>>()?;
        let hits: std::collections::HashSet<u32> = found.into_iter().flatten().collect();
        Ok(candidates
            .iter()
            .copied()
            .filter(|position| hits.contains(position))
            .collect())
    }

    fn rows(&self, positions: &[u32]) -> Result<Vec<EvtxRow>> {
        let mut summaries: HashMap<u32, String> = HashMap::new();
        let mut by_chunk: HashMap<u32, Vec<(u32, u32)>> = HashMap::new();
        for &position in positions {
            let entry = &self.entries[position as usize];
            if entry.rendered() {
                by_chunk
                    .entry(entry.chunk)
                    .or_default()
                    .push((entry.binxml_offset, position));
            }
        }
        let settings = index::settings(false);
        for (chunk, records) in by_chunk {
            let offsets: HashMap<u32, u32> = records.iter().copied().collect();
            let wanted: Vec<u32> = offsets.keys().copied().collect();
            index::visit_records(
                &self.bytes,
                chunk as usize,
                &wanted,
                &settings,
                |offset, record| {
                    if let (Some(&position), Ok((_, event))) =
                        (offsets.get(&offset), index::render(record))
                    {
                        summaries.insert(position, summary(&event));
                    }
                },
            )?;
        }
        Ok(positions
            .iter()
            .map(|&position| {
                let entry = &self.entries[position as usize];
                EvtxRow {
                    index: position,
                    record_id: entry.record_id,
                    time: index::iso_time(entry.time),
                    level: entry.level,
                    level_class: EvtxLevelClass::of(entry.level, entry.keywords),
                    event_id: entry.event_id,
                    provider: self.provider_name(entry).map(str::to_owned),
                    summary: summaries.remove(&position).unwrap_or_default(),
                    recovered: entry.recovered(),
                    unreadable: !entry.rendered(),
                }
            })
            .collect())
    }
}

/// The forwarded message's first line, or the data fields as `Name=Value`.
fn summary(event: &xml::Element) -> String {
    let text = match xml::message(event) {
        Some(message) => message
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default()
            .trim()
            .to_owned(),
        None => {
            let (_, fields) = xml::data_fields(event);
            fields
                .iter()
                .filter(|field| !field.value.is_empty())
                .map(|field| format!("{}={}", field.name, field.value.replace(['\r', '\n'], " ")))
                .collect::<Vec<_>>()
                .join(", ")
        }
    };
    if text.chars().count() > SUMMARY_CHARS {
        let mut short: String = text.chars().take(SUMMARY_CHARS).collect();
        short.push('…');
        short
    } else {
        text
    }
}

struct Digested<'a> {
    file_size: u64,
    header: &'a EvtxFileHeader,
    entries: &'a [Entry],
    chronological: &'a [u32],
    providers: &'a [String],
    chunks: u64,
    failed: u64,
    channels: Vec<String>,
    computers: Vec<String>,
    warnings: Vec<String>,
    warning_count: u64,
}

fn digest(input: Digested<'_>) -> EvtxDigest {
    let entries = input.entries;
    let mut provider_counts = vec![0u64; input.providers.len()];
    let mut level_counts: HashMap<EvtxLevelClass, u64> = HashMap::new();
    let mut id_counts: HashMap<u32, u64> = HashMap::new();
    for entry in entries {
        if let Some(count) = provider_counts.get_mut(entry.provider as usize) {
            *count += 1;
        }
        *level_counts
            .entry(EvtxLevelClass::of(entry.level, entry.keywords))
            .or_default() += 1;
        if let Some(id) = entry.event_id {
            *id_counts.entry(id).or_default() += 1;
        }
    }
    let mut providers: Vec<EvtxCount> = input
        .providers
        .iter()
        .zip(provider_counts)
        .map(|(name, count)| EvtxCount {
            name: name.clone(),
            count,
        })
        .collect();
    providers.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    let levels = EvtxLevelClass::ALL
        .iter()
        .filter_map(|level| {
            level_counts.get(level).map(|&count| EvtxLevelCount {
                level: *level,
                count,
            })
        })
        .collect();
    let mut event_ids: Vec<EvtxIdCount> = id_counts
        .into_iter()
        .map(|(event_id, count)| EvtxIdCount { event_id, count })
        .collect();
    event_ids.sort_by(|a, b| b.count.cmp(&a.count).then(a.event_id.cmp(&b.event_id)));
    event_ids.truncate(MAX_EVENT_IDS);
    let time_at = |position: Option<&u32>| {
        position
            .and_then(|&position| entries.get(position as usize))
            .and_then(|entry| index::iso_time(entry.time))
    };
    let timed = |position: &&u32| entries[**position as usize].time != index::NO_TIME;
    EvtxDigest {
        file_size: input.file_size,
        version: format!(
            "{}.{}",
            input.header.major_version, input.header.minor_version
        ),
        dirty: input.header.flags.contains(HeaderFlags::DIRTY),
        full: input.header.flags.contains(HeaderFlags::FULL),
        header_checksum_ok: input.header.validate_checksum(),
        header_chunks: input.header.chunk_count,
        chunks: input.chunks,
        next_record_id: input.header.next_record_id,
        records: entries.len() as u64,
        recovered: entries.iter().filter(|entry| entry.recovered()).count() as u64,
        failed: input.failed,
        first_time: time_at(input.chronological.iter().find(timed)),
        last_time: time_at(input.chronological.iter().rev().find(timed)),
        channels: input.channels,
        computers: input.computers,
        providers,
        levels,
        event_ids,
        warnings: input.warnings,
        warning_count: input.warning_count,
    }
}
