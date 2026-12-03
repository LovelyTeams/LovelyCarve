//! Pages, counts and exports of a search's hits, read from its chunks in
//! sequence order.
//!
//! The meaning is the former SQL's: `after_seq` keeps hits after the cursor;
//! a keyword keeps hits whose lowercased context preview, file name, file
//! path or pattern contains the lowercased keyword; deduplication then keeps
//! the first hit per file `node_id`, per MD5 or per SHA-256 (falling back to
//! the node id for sources without that digest); `total` counts what is kept.
//! A source's digest is the one stored for it when that is not empty, else the
//! one its hits were written with, as the former in-place update left them.

use std::collections::{HashMap, HashSet};

use case_columns::hits::{Chunk, SourceText};
use case_columns::{HitView, TextMatcher};

use super::chunks::{hit_at, Digests, SearchChunks};
use super::*;
use crate::core::search::global_search_scan::preview_of;

/// A keyword filter.
struct Keyword {
    /// The keyword, lowercased.
    needle: String,
    /// The same, for texts that are ASCII; `None` when the keyword is not.
    ascii: Option<TextMatcher>,
}

impl Keyword {
    fn of(keyword: Option<&str>) -> Option<Self> {
        let needle = keyword
            .map(str::trim)
            .filter(|keyword| !keyword.is_empty())?
            .to_lowercase();
        let ascii = needle
            .is_ascii()
            .then(|| TextMatcher::new(&needle))
            .flatten();
        Some(Self { needle, ascii })
    }

    /// Whether the lowercased `text` contains the keyword. An ASCII text
    /// lowercases to its ASCII folding, so it needs no copy.
    fn matches(&self, text: &str) -> bool {
        if text.is_ascii() {
            self.ascii
                .as_ref()
                .is_some_and(|matcher| matcher.contains(text.as_bytes()))
        } else {
            text.to_lowercase().contains(&self.needle)
        }
    }
}

/// One of the digests of a source.
#[derive(Clone, Copy)]
enum Digest {
    Md5,
    Sha256,
}

/// The `digest` of source `source` (node `node`) of a chunk: the one stored for
/// the node when it is not empty, else the one its hits were written with.
fn source_digest<'a>(
    chunk: &HitView<'a>,
    source: u32,
    node: &str,
    digests: &'a Digests,
    digest: Digest,
) -> anyhow::Result<&'a str> {
    let stored = digests.get(node).map(|(md5, sha256)| match digest {
        Digest::Md5 => md5.as_str(),
        Digest::Sha256 => sha256.as_str(),
    });
    if let Some(stored) = stored.filter(|stored| !stored.is_empty()) {
        return Ok(stored);
    }
    let field = match digest {
        Digest::Md5 => SourceText::Md5,
        Digest::Sha256 => SourceText::Sha256,
    };
    Ok(chunk.source_text(source, field)?)
}

/// The group of a source under digest deduplication: its digest, or its own
/// node id when it has none. Node ids never start with a digest prefix.
fn digest_group(prefix: &str, digest: &str, node: &str) -> String {
    if digest.is_empty() {
        node.to_string()
    } else {
        format!("{prefix}:{digest}")
    }
}

/// What a query keeps, in sequence order.
enum Kept {
    /// Every hit from these rows on, one start per chunk.
    Tail(Vec<u32>),
    /// These (chunk, row) pairs.
    Rows(Vec<(u32, u32)>),
}

fn first_rows(search: &SearchChunks, after_seq: Option<u64>) -> Vec<u32> {
    search
        .chunks
        .iter()
        .map(|chunk| after_seq.map_or(0, |seq| chunk.first_after(seq)))
        .collect()
}

/// The deduplication key of each source of a chunk, as ids shared by all
/// chunks.
fn source_keys(
    chunk: &HitView<'_>,
    distinct: GlobalSearchDistinct,
    digests: &Digests,
    ids: &mut HashMap<String, u32>,
) -> anyhow::Result<Vec<u32>> {
    (0..chunk.source_count())
        .map(|source| {
            let node = chunk.source_text(source, SourceText::NodeId)?;
            let key = match distinct {
                GlobalSearchDistinct::Md5 => digest_group(
                    "md5",
                    source_digest(chunk, source, node, digests, Digest::Md5)?,
                    node,
                ),
                GlobalSearchDistinct::Sha256 => digest_group(
                    "sha",
                    source_digest(chunk, source, node, digests, Digest::Sha256)?,
                    node,
                ),
                GlobalSearchDistinct::None | GlobalSearchDistinct::File => node.to_string(),
            };
            let next = ids.len() as u32;
            Ok(*ids.entry(key).or_insert(next))
        })
        .collect()
}

fn select(search: &SearchChunks, query: &GlobalSearchPageQuery) -> anyhow::Result<Kept> {
    let starts = first_rows(search, query.after_seq);
    let keyword = Keyword::of(query.keyword.as_deref());
    if keyword.is_none() && query.distinct == GlobalSearchDistinct::None {
        return Ok(Kept::Tail(starts));
    }
    let mut key_ids: HashMap<String, u32> = HashMap::new();
    let mut seen: Vec<bool> = Vec::new();
    let mut kept = Vec::new();
    for (index, chunk) in search.chunks.iter().map(Chunk::view).enumerate() {
        let chunk = &chunk;
        let (source_hit, pattern_hit) = match &keyword {
            Some(keyword) => {
                let sources = (0..chunk.source_count())
                    .map(|source| {
                        Ok(
                            keyword.matches(chunk.source_text(source, SourceText::FileName)?)
                                || keyword
                                    .matches(chunk.source_text(source, SourceText::FilePath)?),
                        )
                    })
                    .collect::<anyhow::Result<Vec<bool>>>()?;
                let patterns = (0..chunk.pattern_count())
                    .map(|pattern| Ok(keyword.matches(chunk.pattern(pattern)?.0)))
                    .collect::<anyhow::Result<Vec<bool>>>()?;
                (sources, patterns)
            }
            None => (Vec::new(), Vec::new()),
        };
        let keys = match query.distinct {
            GlobalSearchDistinct::None => Vec::new(),
            distinct => source_keys(chunk, distinct, &search.digests, &mut key_ids)?,
        };
        seen.resize(key_ids.len(), false);
        for row in starts[index]..chunk.row_count() {
            let source = chunk.source_of(row)?;
            if let Some(keyword) = &keyword {
                let matched = source_hit.get(source as usize).copied().unwrap_or(false)
                    || pattern_hit
                        .get(chunk.pattern_of(row)? as usize)
                        .copied()
                        .unwrap_or(false)
                    || match chunk.preview(row)? {
                        Some(preview) => keyword.matches(preview),
                        None => keyword.matches(&preview_of(chunk.context(row)?)),
                    };
                if !matched {
                    continue;
                }
            }
            if let Some(&key) = keys.get(source as usize) {
                if std::mem::replace(&mut seen[key as usize], true) {
                    continue;
                }
            }
            kept.push((index as u32, row));
        }
    }
    Ok(Kept::Rows(kept))
}

impl Kept {
    fn total(&self, search: &SearchChunks) -> u64 {
        match self {
            Self::Tail(starts) => search
                .chunks
                .iter()
                .zip(starts)
                .map(|(chunk, start)| u64::from(chunk.row_count().saturating_sub(*start)))
                .sum(),
            Self::Rows(rows) => rows.len() as u64,
        }
    }

    /// Kept positions `skip .. skip + limit`, as (chunk, row).
    fn window(&self, search: &SearchChunks, skip: u64, limit: u64) -> Vec<(u32, u32)> {
        match self {
            Self::Rows(rows) => {
                let start = usize::try_from(skip).unwrap_or(usize::MAX);
                let take = usize::try_from(limit).unwrap_or(usize::MAX);
                rows.iter().skip(start).take(take).copied().collect()
            }
            Self::Tail(starts) => {
                let mut window = Vec::new();
                let mut skip = skip;
                let mut left = limit;
                for (index, (chunk, start)) in search.chunks.iter().zip(starts).enumerate() {
                    if left == 0 {
                        break;
                    }
                    let available = u64::from(chunk.row_count().saturating_sub(*start));
                    if skip >= available {
                        skip -= available;
                        continue;
                    }
                    let first = u64::from(*start) + skip;
                    let count = (available - skip).min(left);
                    window.extend((first..first + count).map(|row| (index as u32, row as u32)));
                    left -= count;
                    skip = 0;
                }
                window
            }
        }
    }
}

/// The hit at (chunk, row), its chunk's view in `views`.
fn hit_of(
    views: &[HitView<'_>],
    digests: &Digests,
    (chunk, row): (u32, u32),
) -> anyhow::Result<GlobalSearchHit> {
    let view = views.get(chunk as usize).context("hit chunk vanished")?;
    hit_at(view, row, digests)
}

/// The node ids of the files a search hit that have no MD5 yet, once each, in the order of their
/// first hit. Unallocated space and partition gaps are left out: they are regions, not files, and
/// can be far larger than any file. Returns nothing when the evidence was never searched.
pub fn unhashed_file_sources(
    case_dir: &Path,
    image_id: &str,
    search_id: &str,
) -> anyhow::Result<Vec<String>> {
    let Some(conn) = open_reader(case_dir, image_id)? else {
        return Ok(Vec::new());
    };
    let search = SearchChunks::open(&conn, case_dir, image_id, search_id)?;
    drop(conn);
    let mut seen: HashSet<&str> = HashSet::new();
    let mut unhashed = Vec::new();
    for chunk in &search.chunks {
        let view = chunk.view();
        let mut visited = vec![false; view.source_count() as usize];
        for row in 0..view.row_count() {
            let source = view.source_of(row)?;
            let Some(visited) = visited.get_mut(source as usize) else {
                continue;
            };
            if std::mem::replace(visited, true) {
                continue;
            }
            let node = view.source_text(source, SourceText::NodeId)?;
            if !seen.insert(node) {
                continue;
            }
            if view.source_text(source, SourceText::SourceKind)? == "file"
                && source_digest(&view, source, node, &search.digests, Digest::Md5)?.is_empty()
            {
                unhashed.push(node.to_string());
            }
        }
    }
    Ok(unhashed)
}

/// Read one hit page and the count under the same criteria.
pub fn page(
    case_dir: &Path,
    image_id: &str,
    query: &GlobalSearchPageQuery,
) -> anyhow::Result<GlobalSearchPage> {
    let empty = || GlobalSearchPage {
        search_id: query.search_id.clone(),
        items: Vec::new(),
        total: 0,
    };
    let Some(conn) = open_reader(case_dir, image_id)? else {
        return Ok(empty());
    };
    let search = SearchChunks::open(&conn, case_dir, image_id, &query.search_id)?;
    drop(conn);
    let kept = select(&search, query)?;
    let views: Vec<HitView<'_>> = search.chunks.iter().map(Chunk::view).collect();
    let items = kept
        .window(&search, query.skip, query.limit)
        .into_iter()
        .map(|position| hit_of(&views, &search.digests, position))
        .collect::<anyhow::Result<_>>()?;
    Ok(GlobalSearchPage {
        search_id: query.search_id.clone(),
        items,
        total: kept.total(&search),
    })
}

/// Stream all export rows with the same filters and deduplication as the table. Call `sink` per row
/// to bound memory.
pub fn export_rows(
    case_dir: &Path,
    image_id: &str,
    query: &GlobalSearchPageQuery,
    mut sink: impl FnMut(GlobalSearchHit) -> anyhow::Result<()>,
) -> anyhow::Result<u64> {
    let Some(conn) = open_reader(case_dir, image_id)? else {
        return Ok(0);
    };
    let search = SearchChunks::open(&conn, case_dir, image_id, &query.search_id)?;
    drop(conn);
    let kept = select(&search, query)?;
    let views: Vec<HitView<'_>> = search.chunks.iter().map(Chunk::view).collect();
    let mut count = 0u64;
    for position in kept.window(&search, 0, u64::MAX) {
        sink(hit_of(&views, &search.digests, position)?)?;
        count += 1;
    }
    Ok(count)
}
