//! The keywords in every selected encoding, compiled into one automaton that
//! scans each window once.
//!
//! A keyword contributes byte patterns of two kinds:
//!
//! - **Exact** patterns are matched byte for byte: every keyword of a
//!   case-sensitive search; otherwise the non-ASCII keywords (as written and
//!   in their whole-word lower- and upper-case variants) and the ASCII
//!   keywords without letters.
//! - **Folded** patterns are matched ignoring ASCII case: the ASCII keywords
//!   with letters of a case-insensitive search, as lower-case bytes. Their
//!   encoded bytes hold only ASCII and the zero bytes of UTF-16, so the
//!   automaton's ASCII case folding is safe for them.
//!
//! Folding must never reach a non-ASCII keyword: the trail byte of a GBK
//! character or the high byte of a UTF-16 unit can be an ASCII letter. Both
//! kinds still share one automaton. It folds ASCII case as soon as there is a
//! folded pattern, and a hit of an exact pattern then counts only if the
//! bytes it covers are the pattern's own. Equal byte patterns of one kind
//! keep only the source in the highest-priority encoding.
//!
//! The automaton is a DFA with two ways to scan it that report the same hits
//! in the same order: the interleaved walk ([`super::keyword_walk`]), whose
//! speed does not depend on the patterns or the data, and the library's
//! prefiltered search, several times faster where candidate bytes are rare
//! and several times slower where they are dense. Which is faster depends on
//! the data, so the choice is made window by window ([`ScanChoice`]).

use std::collections::HashSet;
use std::time::{Duration, Instant};

use aho_corasick::automaton::Automaton as _;

use super::keyword_search::{ByteHit, SearchEncoding};
use super::keyword_walk::{self, RawHit, WalkScratch};

const SCRATCH_RANGES_KEEP: usize = 1024;
/// Every this many timed windows, the currently slower scan gets one try.
const PROBE_EVERY: u32 = 16;
/// A window shorter than this is neither timed nor used for a try: it is over
/// too quickly to measure.
const MIN_TIMED_BYTES: usize = 32 * 1024;

/// Hit and range buffers reused from window to window.
#[derive(Debug, Default)]
pub struct MatchScratch {
    hits: Vec<LiteralHit>,
    seen_ranges: HashSet<(usize, usize)>,
    raw: Vec<RawHit>,
    walk: WalkScratch,
    choice: ScanChoice,
}

/// The running choice between the prefiltered search and the interleaved
/// walk. Both report the same hits; which is faster depends on the data. The
/// prefilter wins by a wide margin where its candidate bytes are rare and
/// loses by as much where they are dense (a UTF-16BE pattern over runs of
/// zero bytes, text full of one letter). Each scan keeps a moving average of
/// its nanoseconds per KiB and the faster one is used; every
/// [`PROBE_EVERY`] windows the other gets a try, to follow the data as it
/// changes.
#[derive(Debug, Default)]
struct ScanChoice {
    /// Nanoseconds per KiB; 0 until measured.
    prefilter_cost: f32,
    walk_cost: f32,
    windows: u32,
}

impl ScanChoice {
    /// Whether this window is scanned with the prefilter.
    fn use_prefilter(&mut self, bytes: usize) -> bool {
        let prefilter_faster = self.walk_cost == 0.0
            || (self.prefilter_cost != 0.0 && self.prefilter_cost <= self.walk_cost);
        if bytes < MIN_TIMED_BYTES || self.prefilter_cost == 0.0 {
            return prefilter_faster;
        }
        if self.walk_cost == 0.0 {
            return false;
        }
        self.windows = self.windows.wrapping_add(1);
        let probe = self.windows.is_multiple_of(PROBE_EVERY);
        prefilter_faster != probe
    }

    fn record(&mut self, prefilter: bool, bytes: usize, elapsed: Duration) {
        let cost = (elapsed.as_nanos() as f32 * 1024.0 / bytes as f32).max(f32::MIN_POSITIVE);
        let slot = if prefilter {
            &mut self.prefilter_cost
        } else {
            &mut self.walk_cost
        };
        *slot = if *slot == 0.0 {
            cost
        } else {
            *slot * 0.75 + cost * 0.25
        };
    }
}

#[derive(Debug)]
struct LiteralHit {
    hit: ByteHit,
    priority: usize,
}

struct PatternSource {
    encoding: SearchEncoding,
    keyword_index: usize,
    priority: usize,
    /// The bytes of an exact pattern inside an automaton that folds ASCII
    /// case: a hit counts only where the buffer holds exactly these. `None`
    /// where the automaton's own match is final.
    exact_bytes: Option<Vec<u8>>,
}

struct LiteralMatcher {
    scanner: Scanner,
    sources: Vec<PatternSource>,
    /// Exact and folded patterns are both present: one byte range can then be
    /// hit once of each kind.
    dual: bool,
    max_pattern_len: usize,
}

/// The automaton.
enum Scanner {
    /// A DFA, scanned by the interleaved walk and, when the library built a
    /// prefilter for it, by the prefiltered search as well ([`ScanChoice`]).
    Dfa {
        dfa: Box<aho_corasick::dfa::DFA>,
        prefilter: bool,
    },
    /// What the library picks when a DFA cannot be built (too many patterns),
    /// scanned by its overlapping search.
    Library(aho_corasick::AhoCorasick),
}

/// The keyword matcher of one search.
#[derive(Default)]
pub(super) struct LiteralMatchers {
    matcher: Option<LiteralMatcher>,
    pub max_pattern_len: usize,
}

/// The `(byte pattern, keyword index)` list of one pattern kind in one
/// encoding. Patterns are deduplicated by their bytes (the first stays, in
/// insertion order).
///
/// With `folded`, only pure ASCII keywords are taken, as the encoded bytes of
/// their lower-case form, to be matched through the automaton's ASCII case
/// folding. Otherwise every keyword is taken, and a case-insensitive search
/// adds the `to_lowercase()` / `to_uppercase()` variants of non-ASCII
/// keywords ("ÄPFEL" also finds "äpfel"; mixed case is not expanded, the
/// match stays byte exact).
///
/// In a case-insensitive search an ASCII keyword with letters is a folded
/// pattern only: ASCII folding maps bytes one to one, so the folded pattern
/// finds everything the exact one would, in any mix of cases. An ASCII
/// keyword without letters ("123") folds to itself and has no folded
/// pattern, so it stays exact.
fn encode_patterns(
    deduped: &[String],
    encoding: SearchEncoding,
    case_sensitive: bool,
    folded: bool,
) -> (Vec<Vec<u8>>, Vec<usize>) {
    let mut patterns: Vec<Vec<u8>> = Vec::new();
    let mut pattern_keyword: Vec<usize> = Vec::new();
    let mut seen_patterns = HashSet::new();
    for (keyword_index, keyword) in deduped.iter().enumerate() {
        let mut variants: Vec<String> = Vec::new();
        if folded {
            // Only a pure ASCII keyword has a folded form, and one without
            // letters folds to itself: its exact pattern already covers it.
            if keyword.is_ascii() && keyword.bytes().any(|byte| byte.is_ascii_alphabetic()) {
                variants.push(keyword.to_ascii_lowercase());
            }
        } else {
            // An ASCII keyword with letters is a folded pattern (see above);
            // the rest (non-ASCII, no letters) are exact.
            if !case_sensitive
                && keyword.is_ascii()
                && keyword.bytes().any(|byte| byte.is_ascii_alphabetic())
            {
                continue;
            }
            variants.push(keyword.clone());
            if !case_sensitive && !keyword.is_ascii() {
                variants.push(keyword.to_lowercase());
                variants.push(keyword.to_uppercase());
            }
        }
        for variant in variants {
            // A non-ASCII variant has no bytes in ASCII (`encode` would
            // substitute its UTF-8 bytes and produce false hits): skip it.
            if encoding == SearchEncoding::Ascii && !variant.is_ascii() {
                continue;
            }
            let bytes = encoding.encode(&variant);
            if bytes.is_empty() {
                continue;
            }
            if seen_patterns.insert(bytes.clone()) {
                patterns.push(bytes);
                pattern_keyword.push(keyword_index);
            }
        }
    }
    (patterns, pattern_keyword)
}

impl LiteralMatcher {
    fn build(
        keywords: &[String],
        encodings: &[SearchEncoding],
        case_sensitive: bool,
    ) -> Option<Self> {
        let mut patterns: Vec<Vec<u8>> = Vec::new();
        // The source of each pattern, and whether it is a folded one.
        let mut sources: Vec<(PatternSource, bool)> = Vec::new();
        let kinds: &[bool] = if case_sensitive {
            &[false]
        } else {
            &[false, true]
        };
        for &folded in kinds {
            let mut seen = HashSet::new();
            for (rank, &encoding) in encodings.iter().enumerate() {
                let (encoded, keyword_indices) =
                    encode_patterns(keywords, encoding, case_sensitive, folded);
                for (bytes, keyword_index) in encoded.into_iter().zip(keyword_indices) {
                    if seen.insert(bytes.clone()) {
                        patterns.push(bytes);
                        let source = PatternSource {
                            encoding,
                            keyword_index,
                            // Within one encoding an exact hit outranks a
                            // folded one.
                            priority: rank * 2 + usize::from(folded),
                            exact_bytes: None,
                        };
                        sources.push((source, folded));
                    }
                }
            }
        }
        if patterns.is_empty() {
            return None;
        }
        let folds = sources.iter().any(|(_, folded)| *folded);
        let dual = folds && sources.iter().any(|(_, folded)| !folded);
        let sources: Vec<PatternSource> = sources
            .into_iter()
            .zip(&patterns)
            .map(|((mut source, folded), bytes)| {
                source.exact_bytes = (folds && !folded).then(|| bytes.clone());
                source
            })
            .collect();
        let built = aho_corasick::dfa::DFA::builder()
            .match_kind(aho_corasick::MatchKind::Standard)
            .ascii_case_insensitive(folds)
            .build(&patterns);
        let scanner = match built {
            Ok(dfa) => Scanner::Dfa {
                prefilter: dfa.prefilter().is_some(),
                dfa: Box::new(dfa),
            },
            Err(_) => {
                match aho_corasick::AhoCorasickBuilder::new()
                    .match_kind(aho_corasick::MatchKind::Standard)
                    .ascii_case_insensitive(folds)
                    .build(&patterns)
                {
                    Ok(ac) => Scanner::Library(ac),
                    Err(err) => {
                        tracing::warn!("keyword_search: combined matcher build failed: {err}");
                        return None;
                    }
                }
            }
        };
        let max_pattern_len = match &scanner {
            Scanner::Library(ac) => ac.max_pattern_len(),
            Scanner::Dfa { dfa, .. } => dfa.max_pattern_len(),
        };
        Some(Self {
            scanner,
            sources,
            dual,
            max_pattern_len,
        })
    }

    /// Append to `out` the hits in `buffer` that end after the carry, in
    /// ascending order of end position and, at one end position, in the
    /// automaton's pattern order. Either scan produces the same output.
    fn scan(
        &self,
        buffer: &[u8],
        carry_len: usize,
        raw: &mut Vec<RawHit>,
        walk: &mut WalkScratch,
        choice: &mut ScanChoice,
        out: &mut Vec<LiteralHit>,
    ) {
        match &self.scanner {
            Scanner::Library(ac) => {
                out.extend(
                    ac.find_overlapping_iter(buffer)
                        .filter(|found| found.end() > carry_len)
                        .filter_map(|found| {
                            let len = found.end() - found.start();
                            self.hit(buffer, found.end(), len, found.pattern().as_usize())
                        }),
                );
            }
            Scanner::Dfa { dfa, prefilter } => {
                raw.clear();
                let with_prefilter = *prefilter && choice.use_prefilter(buffer.len());
                let timed = (*prefilter && buffer.len() >= MIN_TIMED_BYTES).then(Instant::now);
                if with_prefilter {
                    keyword_walk::find_overlapping_prefiltered(dfa, buffer, carry_len, raw);
                } else {
                    keyword_walk::find_overlapping(dfa, buffer, carry_len, walk, raw);
                }
                if let Some(started) = timed {
                    choice.record(with_prefilter, buffer.len(), started.elapsed());
                }
                out.extend(raw.iter().filter_map(|&(end, pattern)| {
                    self.hit(buffer, end, dfa.pattern_len(pattern), pattern.as_usize())
                }));
            }
        }
    }

    /// The hit of `pattern` ending at `end`, or `None` when an exact pattern
    /// only matched through the automaton's case folding.
    fn hit(&self, buffer: &[u8], end: usize, len: usize, pattern: usize) -> Option<LiteralHit> {
        let source = &self.sources[pattern];
        let start = end - len;
        if let Some(exact) = &source.exact_bytes {
            if buffer.get(start..end) != Some(exact.as_slice()) {
                return None;
            }
        }
        Some(LiteralHit {
            hit: ByteHit {
                start,
                len,
                keyword_index: source.keyword_index,
                encoding: source.encoding,
            },
            priority: source.priority,
        })
    }
}

impl LiteralMatchers {
    pub fn build(keywords: &[String], encodings: &[SearchEncoding], case_sensitive: bool) -> Self {
        let matcher = LiteralMatcher::build(keywords, encodings, case_sensitive);
        let max_pattern_len = matcher
            .as_ref()
            .map_or(0, |matcher| matcher.max_pattern_len);
        Self {
            matcher,
            max_pattern_len,
        }
    }

    pub fn scan(
        &self,
        buffer: &[u8],
        carry_len: usize,
        out: &mut Vec<ByteHit>,
        scratch: &mut MatchScratch,
    ) {
        let Some(matcher) = &self.matcher else {
            return;
        };
        let MatchScratch {
            hits,
            seen_ranges,
            raw,
            walk,
            choice,
        } = scratch;
        hits.clear();
        matcher.scan(buffer, carry_len, raw, walk, choice, hits);
        // Patterns of one kind were deduplicated when they were compiled, so
        // no byte range is hit by two of them: nothing to collect or hash per
        // hit. Pure ASCII keywords and case-sensitive searches take this path.
        if !matcher.dual {
            let start = out.len();
            out.extend(hits.iter().map(|found| found.hit));
            out[start..].sort_by_key(|hit| hit.encoding as usize);
            return;
        }
        // An exact and a folded pattern can hit the same range. The encoding
        // priority decides which one reports it: a lower-priority exact hit
        // must not get ahead of a higher-priority folded one. The sort is
        // stable, so overlapping hits of one encoding keep their order.
        if seen_ranges.capacity() > SCRATCH_RANGES_KEEP {
            *seen_ranges = HashSet::new();
        } else {
            seen_ranges.clear();
        }
        hits.sort_by_key(|found| found.priority);
        for found in hits.iter() {
            if seen_ranges.insert((found.hit.start, found.hit.len)) {
                out.push(found.hit);
            }
        }
    }
}

#[cfg(test)]
#[path = "keyword_literals_tests.rs"]
mod tests;
