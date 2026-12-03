//! Building hit records and trimming their contexts.

use crate::core::filesystem::tree::fs_tree::FsSession;
use crate::core::search::global_search_store::GlobalSearchHit;

use super::window::{context_span, FileHit};
use super::{ScanPool, ScanSource};

/// Limits of the context preview and of the full context.
pub(super) const CONTEXT_PREVIEW_CHARS: usize = 180;
pub(super) const CONTEXT_FULL_CHARS: usize = 2048;
pub(super) const CONTEXT_FULL_LINES: usize = 24;

/// Build the stored records of a source's hits. A hit whose leading context
/// the scan window did not hold (a very long regex hit) is read back here.
pub(super) fn build_records(
    session: &mut FsSession<'_>,
    pool: &ScanPool<'_>,
    source: &ScanSource,
    hits: Vec<FileHit>,
    match_count: u64,
) -> Vec<GlobalSearchHit> {
    hits.into_iter()
        .map(|mut hit| {
            let raw = match hit.context.take() {
                Some(bytes) => bytes,
                None => {
                    let (start, end) = context_span(hit.absolute, hit.len);
                    match session.read_file_range(source.read_id(), start, (end - start) as usize) {
                        Ok(bytes) => bytes,
                        Err(err) => {
                            tracing::debug!(
                                "global_search context read failed node={}: {err:#}",
                                source.node_id
                            );
                            Vec::new()
                        }
                    }
                }
            };
            build_hit_record(
                source,
                &hit,
                &raw,
                pool.patterns,
                pool.keyword_count,
                match_count,
            )
        })
        .collect()
}

/// Build one hit record; `raw` holds the bytes of [`context_span`].
fn build_hit_record(
    source: &ScanSource,
    hit: &FileHit,
    raw: &[u8],
    patterns: &[String],
    keyword_count: usize,
    match_count: u64,
) -> GlobalSearchHit {
    let pattern = patterns.get(hit.pattern_index).cloned().unwrap_or_default();
    let pattern_kind = if hit.pattern_index < keyword_count {
        "keyword"
    } else {
        "regex"
    };
    let decoded = hit.encoding.decode_to_string(raw);
    GlobalSearchHit {
        hit_seq: 0,
        node_id: source.node_id.clone(),
        volume_key: source.volume_key.clone(),
        file_path: if source.volume_key.is_empty() {
            source.path.clone()
        } else {
            format!("{}:{}", source.volume_key, source.path)
        },
        file_name: source.name.clone(),
        file_size: source.size_bytes,
        file_offset: hit.absolute,
        match_len: hit.len as u64,
        encoding: hit.encoding.label().to_string(),
        pattern,
        pattern_kind: pattern_kind.to_string(),
        match_count,
        context_preview: collapse_newlines(&decoded, CONTEXT_PREVIEW_CHARS),
        context_full: context_full(&decoded, CONTEXT_FULL_CHARS, CONTEXT_FULL_LINES),
        md5: String::new(),
        sha256: String::new(),
        source_kind: source.source_kind.to_string(),
    }
}

/// The preview a hit's context gives: what the store derives when a hit's
/// stored preview equals it.
pub(crate) fn preview_of(context: &str) -> String {
    collapse_newlines(context, CONTEXT_PREVIEW_CHARS)
}

/// Replace `\r\n` / `\n` with " / " and cut to `cap` characters.
pub(super) fn collapse_newlines(text: &str, cap: usize) -> String {
    let mut out = String::with_capacity(text.len().min(cap.saturating_mul(4)));
    let mut emitted = 0usize;
    let mut first = true;
    for line in text.split('\n') {
        let line = line.trim_suffix('\r');
        if !first {
            if emitted + 3 >= cap {
                break;
            }
            out.push_str(" / ");
            emitted += 3;
        }
        first = false;
        let take = cap.saturating_sub(emitted);
        // The first `take` characters; an ASCII line needs no character walk.
        let (clipped, chars) = if line.is_ascii() {
            let end = take.min(line.len());
            (&line[..end], end)
        } else {
            match line.char_indices().nth(take) {
                Some((end, _)) => (&line[..end], take),
                None => (line, line.chars().count()),
            }
        };
        emitted += chars;
        out.push_str(clipped);
        if emitted >= cap {
            break;
        }
    }
    out
}

/// Keep the line breaks and cut to `cap_chars` characters or about
/// `cap_lines` lines.
pub(super) fn context_full(text: &str, cap_chars: usize, cap_lines: usize) -> String {
    let mut out = String::with_capacity(cap_chars.min(text.len()));
    let mut lines = 0usize;
    for (chars, ch) in text.chars().enumerate() {
        if ch == '\n' {
            lines += 1;
            if lines >= cap_lines {
                break;
            }
        }
        if chars >= cap_chars {
            break;
        }
        out.push(ch);
    }
    out
}
