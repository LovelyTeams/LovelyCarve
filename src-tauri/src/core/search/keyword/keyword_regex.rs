//! Multi-encoding regex search and mapping of matches to source byte offsets.
//!
//! The keyword path uses literal Aho-Corasick matching.
//! [`crate::core::search::keyword::keyword_search::MatcherSet`] combines the regex and keyword
//! paths within one scan.
//!
//! - **ASCII and UTF-8.** Run `regex::bytes::Regex` on the raw buffer. Pattern text already uses
//!   the target bytes, matches give byte offsets, and the regex syntax remains intact. A pure ASCII
//!   pattern needs only the ASCII engine when both paths apply.
//! - **GBK and UTF-16.** Decode lossily and run `regex::Regex` on text. Matching encoded bytes
//!   would split character classes and mix regex syntax with encoding bytes, such as UTF-16 high
//!   zero bytes. Map matches back using UTF-16 code units (two for supplementary characters) or
//!   actual GBK decoder consumption from [`crate::core::search::keyword::gbk_units`]. 0x80,
//!   four-byte sequences, and malformed input do not have widths that can be inferred from the
//!   decoded character. Decode once for all regexes using an encoding.
//! - **Required-literal prefilter.** [`required_literals`] derives alternatives such that every
//!   match contains at least one. Search their encodings in raw bytes first and skip decoding and
//!   regex matching on blocks that contain none. Use only literals that correspond to source bytes:
//!   UTF-16 characters except the replacement character, and ASCII fragments for GBK because
//!   GB18030 can represent non-ASCII characters in multiple byte forms.
//! - **Chunk boundaries.** Drop matches wholly inside carry (`start + len <= carry_len`) because
//!   the previous block reported them. Keep matches that cross the boundary. Variable-length
//!   regexes have no maximum pattern length, so use [`REGEX_CARRY_BYTES`] and accept that matches
//!   spanning more than this window may be missed.
//! - **Match semantics.** Skip empty matches such as empty `a*` matches. Regex uses its standard
//!   leftmost-first non-overlapping matching. The keyword matcher reports overlaps.

use std::collections::HashSet;

use aho_corasick::AhoCorasick;
use regex::bytes::Regex as ByteRegex;
use regex::Regex as TextRegex;
use regex_syntax::hir::{Class, Hir, HirKind};

use crate::core::search::keyword::gbk_units::GbkUnits;
use crate::core::search::keyword::keyword_search::{ByteHit, SearchEncoding};

/// Fixed carry window for regexes. A 64 KiB window covers typical cross-block matches and adds
/// roughly 1.5% repeat scanning to a 4 MiB block.
pub const REGEX_CARRY_BYTES: usize = 64 * 1024;

/// Maximum number of required literals, which also caps case-insensitive combinations obtained by
/// expanding character classes.
const MAX_REQUIRED_LITERALS: usize = 64;
/// Maximum characters in a required literal.
const MAX_REQUIRED_LITERAL_CHARS: usize = 32;
/// Maximum size of a character class expanded into literals, including `(?i)` case variants.
const MAX_CLASS_LITERALS: usize = 8;

/// One regex that searches raw ASCII or UTF-8 bytes directly.
struct ByteMatcher {
    encoding: SearchEncoding,
    regex_index: usize,
    re: ByteRegex,
}

/// All text regexes for one encoding. They share one decode per block.
struct TextGroup {
    encoding: SearchEncoding,
    matchers: Vec<TextMatcher>,
}

/// One regex on the decoded-text path.
struct TextMatcher {
    regex_index: usize,
    re: TextRegex,
    /// Required literal bytes in this encoding. If the raw buffer contains none, it cannot match.
    /// `None` means prefiltering was unavailable, and each block is decoded and matched.
    prefilter: Option<AhoCorasick>,
}

/// Regex matcher for a group of patterns across encodings.
pub struct RegexMatcherSet {
    byte_matchers: Vec<ByteMatcher>,
    /// Order by [`SearchEncoding::ALL`] so the first match wins during cross-encoding
    /// deduplication.
    text_groups: Vec<TextGroup>,
    pattern_base: usize,
    /// A regex has positional assertions (`^`, `$`, `\b`, ...): its hits
    /// depend on where the buffer starts and ends, not on the bytes alone.
    position_dependent: bool,
}

impl RegexMatcherSet {
    /// Compile the caller's deduplicated regexes for selected encodings. Report compilation errors
    /// by pattern and error, removing duplicates across encodings. Continue to build usable
    /// matchers and let the caller decide whether to reject the search as invalid input.
    pub fn build(
        patterns: &[String],
        case_sensitive: bool,
        encodings: &[SearchEncoding],
        pattern_base: usize,
    ) -> (Self, Vec<String>) {
        let flags = format!("{}(?s)", if case_sensitive { "" } else { "(?i)" });
        let mut byte_matchers = Vec::new();
        let mut text_groups: Vec<TextGroup> = Vec::new();
        let mut failures = Vec::new();
        let mut seen_failures = HashSet::new();
        let ascii_selected = encodings.contains(&SearchEncoding::Ascii);
        let required: Vec<Option<Vec<String>>> = patterns
            .iter()
            .map(|pattern| required_literals(&format!("{flags}{pattern}")))
            .collect();
        for encoding in encodings {
            for (regex_index, pattern) in patterns.iter().enumerate() {
                let source = format!("{flags}{pattern}");
                let built: Result<(), String> = match encoding {
                    // The ASCII path accepts only ASCII patterns. Other patterns are covered by
                    // UTF-8, GBK, or UTF-16.
                    SearchEncoding::Ascii if !pattern.is_ascii() => Ok(()),
                    // A pure ASCII pattern shares the same regex and hits across ASCII and UTF-8.
                    // Skip a second scan that would only produce cross-encoding duplicates.
                    SearchEncoding::Utf8 if ascii_selected && pattern.is_ascii() => Ok(()),
                    SearchEncoding::Ascii | SearchEncoding::Utf8 => ByteRegex::new(&source)
                        .map(|re| {
                            byte_matchers.push(ByteMatcher {
                                encoding: *encoding,
                                regex_index,
                                re,
                            });
                        })
                        .map_err(|err| err.to_string()),
                    SearchEncoding::Gbk | SearchEncoding::Utf16Le | SearchEncoding::Utf16Be => {
                        TextRegex::new(&source)
                            .map(|re| {
                                let prefilter = required[regex_index]
                                    .as_deref()
                                    .and_then(|literals| encoded_prefilter(literals, *encoding));
                                let matcher = TextMatcher {
                                    regex_index,
                                    re,
                                    prefilter,
                                };
                                match text_groups
                                    .iter_mut()
                                    .find(|group| group.encoding == *encoding)
                                {
                                    Some(group) => group.matchers.push(matcher),
                                    None => text_groups.push(TextGroup {
                                        encoding: *encoding,
                                        matchers: vec![matcher],
                                    }),
                                }
                            })
                            .map_err(|err| err.to_string())
                    }
                };
                if let Err(message) = built {
                    let failure = format!("{pattern}: {message}");
                    if seen_failures.insert(failure.clone()) {
                        failures.push(failure);
                    }
                }
            }
        }
        // A pattern that does not parse counts as position-dependent; the
        // compile above has already reported it as a failure.
        let position_dependent = patterns.iter().any(|pattern| {
            regex_syntax::parse(&format!("{flags}{pattern}"))
                .map_or(true, |hir| !hir.properties().look_set().is_empty())
        });
        (
            Self {
                byte_matchers,
                text_groups,
                pattern_base,
                position_dependent,
            },
            failures,
        )
    }

    /// Whether no matcher was built because no selected encoding can express any regex.
    pub fn is_empty(&self) -> bool {
        self.byte_matchers.is_empty() && self.text_groups.is_empty()
    }

    /// Whether a regex has positional assertions. Such a regex can give
    /// different results over buffers with the same bytes and different
    /// lengths (see
    /// [`crate::core::search::keyword::keyword_search::MatcherSet::zero_windows_never_match`]).
    pub fn position_dependent(&self) -> bool {
        self.position_dependent
    }

    /// Append regex matches from carry and the new block. Deduplicate the same start, length, and
    /// regex across encodings. Distinct regexes can report the same span. Drop zero-length matches.
    pub fn scan_chunk(&self, buffer: &[u8], carry_len: usize, out: &mut Vec<ByteHit>) {
        let mut seen: HashSet<(usize, usize, usize)> = HashSet::new();
        for matcher in &self.byte_matchers {
            let keyword_index = self.pattern_base + matcher.regex_index;
            for hit in matcher.re.find_iter(buffer) {
                let start = hit.start();
                let len = hit.end() - start;
                if len == 0 || start + len <= carry_len {
                    continue;
                }
                if seen.insert((start, len, keyword_index)) {
                    out.push(ByteHit {
                        start,
                        len,
                        keyword_index,
                        encoding: matcher.encoding,
                    });
                }
            }
        }
        for group in &self.text_groups {
            let mut decoded: Option<String> = None;
            for matcher in &group.matchers {
                if let Some(prefilter) = &matcher.prefilter {
                    if !prefilter.is_match(buffer) {
                        continue;
                    }
                }
                let text = decoded.get_or_insert_with(|| group.encoding.decode_to_string(buffer));
                let keyword_index = self.pattern_base + matcher.regex_index;
                // find_iter returns non-overlapping ranges sorted by start.
                let spans: Vec<(usize, usize)> = matcher
                    .re
                    .find_iter(text)
                    .map(|hit| (hit.start(), hit.end()))
                    .filter(|(start, end)| end > start)
                    .collect();
                if spans.is_empty() {
                    continue;
                }
                let mut emit = |start: usize, len: usize| {
                    // Offsets are mapped character by character. An out-of-bounds range implies a
                    // mismatch between the decoder and byte accounting. Drop it rather than
                    // reporting the wrong offset.
                    if start + len <= carry_len || start + len > buffer.len() {
                        return;
                    }
                    if seen.insert((start, len, keyword_index)) {
                        out.push(ByteHit {
                            start,
                            len,
                            keyword_index,
                            encoding: group.encoding,
                        });
                    }
                };
                if group.encoding == SearchEncoding::Gbk {
                    let mut units = GbkUnits::new(buffer);
                    map_char_spans(text, &spans, |_| units.next().unwrap_or(1), &mut emit);
                } else {
                    map_char_spans(text, &spans, |ch| ch.len_utf16() * 2, &mut emit);
                }
            }
        }
    }
}

/// Encode required literals as a byte prefilter for `encoding`. Keep each literal's longest
/// contiguous fragment with an exact source-byte representation. A match containing the literal
/// also contains that fragment. Exclude replacement characters for UTF-16 and keep only ASCII for
/// GBK. If any literal has no usable fragment, discard the whole prefilter to avoid missing matches
/// from that alternative.
fn encoded_prefilter(literals: &[String], encoding: SearchEncoding) -> Option<AhoCorasick> {
    let mut needles: Vec<Vec<u8>> = Vec::new();
    for literal in literals {
        let keep: fn(char) -> bool = match encoding {
            SearchEncoding::Gbk => |ch| ch.is_ascii(),
            SearchEncoding::Utf16Le | SearchEncoding::Utf16Be => |ch| ch != '\u{FFFD}',
            SearchEncoding::Ascii | SearchEncoding::Utf8 => return None,
        };
        let fragment = longest_run(literal, keep);
        if fragment.is_empty() {
            return None;
        }
        let bytes = encoding.encode(fragment);
        if !needles.contains(&bytes) {
            needles.push(bytes);
        }
    }
    match AhoCorasick::new(&needles) {
        Ok(prefilter) => Some(prefilter),
        Err(err) => {
            tracing::warn!("keyword_regex: {encoding:?} prefilter build failed: {err}");
            None
        }
    }
}

/// Longest contiguous fragment of `text` whose characters all satisfy `keep`.
fn longest_run(text: &str, keep: fn(char) -> bool) -> &str {
    let mut best = "";
    let mut run_start: Option<usize> = None;
    for (index, ch) in text
        .char_indices()
        .chain(std::iter::once((text.len(), '\0')))
    {
        let at_end = index == text.len();
        match (at_end || !keep(ch), run_start) {
            (true, Some(start)) => {
                if index - start > best.len() {
                    best = &text[start..index];
                }
                run_start = None;
            }
            (false, None) => run_start = Some(index),
            (true, None) | (false, Some(_)) => {}
        }
    }
    best
}

/// Literal characterization of the strings a regex fragment can match.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TextReq {
    /// A match equals one of these literals, which may concatenate with adjacent nodes.
    Exact(Vec<String>),
    /// A match contains at least one of these literals.
    Contains(Vec<String>),
    /// No usable characterization.
    Unknown,
}

/// Return required literals such that every match contains at least one. Return `None` when no
/// literals can be inferred or an alternative is empty, and skip the text prefilter.
fn required_literals(pattern: &str) -> Option<Vec<String>> {
    let hir = regex_syntax::parse(pattern).ok()?;
    let literals = match text_req(&hir) {
        TextReq::Exact(literals) | TextReq::Contains(literals) => literals,
        TextReq::Unknown => return None,
    };
    (!literals.is_empty() && literals.iter().all(|literal| !literal.is_empty())).then_some(literals)
}

fn text_req(hir: &Hir) -> TextReq {
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => TextReq::Exact(vec![String::new()]),
        HirKind::Literal(literal) => match std::str::from_utf8(&literal.0) {
            Ok(text) => TextReq::Exact(vec![text.to_string()]),
            Err(_) => TextReq::Unknown,
        },
        HirKind::Class(Class::Unicode(class)) => {
            let mut chars = Vec::new();
            for range in class.ranges() {
                for ch in range.start()..=range.end() {
                    if chars.len() == MAX_CLASS_LITERALS {
                        return TextReq::Unknown;
                    }
                    chars.push(ch.to_string());
                }
            }
            if chars.is_empty() {
                TextReq::Unknown
            } else {
                TextReq::Exact(chars)
            }
        }
        HirKind::Class(Class::Bytes(_)) => TextReq::Unknown,
        HirKind::Capture(capture) => text_req(&capture.sub),
        HirKind::Repetition(repetition) => {
            if repetition.min == 0 {
                return TextReq::Unknown;
            }
            match text_req(&repetition.sub) {
                TextReq::Exact(literals) if repetition.max == Some(1) => TextReq::Exact(literals),
                TextReq::Exact(literals) | TextReq::Contains(literals) => {
                    TextReq::Contains(literals)
                }
                TextReq::Unknown => TextReq::Unknown,
            }
        }
        HirKind::Concat(children) => concat_req(children),
        HirKind::Alternation(children) => alternation_req(children),
    }
}

/// In concatenations, combine neighboring exact alternatives by Cartesian product to form longer
/// literals. Other nodes split these runs. A repetition that requires at least one match, such as
/// `x+` or `x{2,}`, begins and ends with the inner match, so it can complete one run and start
/// another. A fully exact concatenation remains exact. Otherwise select the most selective
/// candidate run as a contains requirement.
fn concat_req(children: &[Hir]) -> TextReq {
    let mut candidates: Vec<Vec<String>> = Vec::new();
    let mut run = vec![String::new()];
    let mut exact = true;
    for child in children {
        if let HirKind::Repetition(repetition) = child.kind() {
            if repetition.min >= 1 && repetition.max != Some(1) {
                if let TextReq::Exact(literals) = text_req(&repetition.sub) {
                    extend_run(&mut run, &literals, &mut candidates);
                    candidates.push(std::mem::replace(&mut run, literals));
                    exact = false;
                    continue;
                }
            }
        }
        match text_req(child) {
            TextReq::Exact(literals) => {
                if !extend_run(&mut run, &literals, &mut candidates) {
                    exact = false;
                }
            }
            TextReq::Contains(literals) => {
                candidates.push(std::mem::replace(&mut run, vec![String::new()]));
                candidates.push(literals);
                exact = false;
            }
            TextReq::Unknown => {
                candidates.push(std::mem::replace(&mut run, vec![String::new()]));
                exact = false;
            }
        }
    }
    if exact {
        return TextReq::Exact(run);
    }
    candidates.push(run);
    candidates
        .into_iter()
        .filter(|literals| {
            !literals.is_empty() && literals.iter().all(|literal| !literal.is_empty())
        })
        .max_by_key(|literals| {
            let shortest = literals
                .iter()
                .map(|literal| literal.chars().count())
                .min()
                .unwrap_or(0);
            (shortest, std::cmp::Reverse(literals.len()))
        })
        .map_or(TextReq::Unknown, TextReq::Contains)
}

/// Extend a run by one exact node. If combinations or literal length exceed the limit, save the
/// current run as a candidate, start a new run from this node, and return false because exact
/// concatenation was broken.
fn extend_run(
    run: &mut Vec<String>,
    literals: &[String],
    candidates: &mut Vec<Vec<String>>,
) -> bool {
    let too_many = run.len().saturating_mul(literals.len()) > MAX_REQUIRED_LITERALS;
    let too_long = run
        .iter()
        .map(|literal| literal.chars().count())
        .max()
        .unwrap_or(0)
        + literals
            .iter()
            .map(|literal| literal.chars().count())
            .max()
            .unwrap_or(0)
        > MAX_REQUIRED_LITERAL_CHARS;
    if too_many || too_long {
        candidates.push(std::mem::replace(run, literals.to_vec()));
        return false;
    }
    let mut product = Vec::with_capacity(run.len() * literals.len());
    for prefix in run.iter() {
        for literal in literals {
            let joined = format!("{prefix}{literal}");
            if !product.contains(&joined) {
                product.push(joined);
            }
        }
    }
    *run = product;
    true
}

/// Take the union when every branch of an alternation is characterized. The union is exact if every
/// branch is exact.
fn alternation_req(children: &[Hir]) -> TextReq {
    let mut union: Vec<String> = Vec::new();
    let mut exact = true;
    for child in children {
        let literals = match text_req(child) {
            TextReq::Exact(literals) => literals,
            TextReq::Contains(literals) => {
                exact = false;
                literals
            }
            TextReq::Unknown => return TextReq::Unknown,
        };
        for literal in literals {
            if !union.contains(&literal) {
                union.push(literal);
            }
        }
        if union.len() > MAX_REQUIRED_LITERALS {
            return TextReq::Unknown;
        }
    }
    if exact {
        TextReq::Exact(union)
    } else {
        TextReq::Contains(union)
    }
}

/// Map sorted, non-overlapping `regex::Match` ranges from decoded UTF-8 byte offsets back to source
/// byte offsets. Make one pass through the decoded characters and call `char_bytes` once per
/// character in order to accumulate source byte widths.
fn map_char_spans(
    decoded: &str,
    spans: &[(usize, usize)],
    mut char_bytes: impl FnMut(char) -> usize,
    mut emit: impl FnMut(usize, usize),
) {
    let mut next_span = 0usize;
    // Current open range's source start and match index. Non-overlapping ranges ensure that at most
    // one is open.
    let mut open: Option<(usize, usize)> = None;
    let mut byte_index = 0usize;
    for (decoded_pos, ch) in decoded.char_indices() {
        while next_span < spans.len() && spans[next_span].0 == decoded_pos {
            open = Some((byte_index, next_span));
            next_span += 1;
        }
        byte_index += char_bytes(ch);
        if let Some((start, span_index)) = open {
            if spans[span_index].1 == decoded_pos + ch.len_utf8() {
                emit(start, byte_index - start);
                open = None;
            }
        }
    }
}

#[cfg(test)]
#[path = "keyword_regex_tests.rs"]
mod tests;
