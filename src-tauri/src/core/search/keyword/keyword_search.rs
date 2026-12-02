//! Multi-encoding keyword and regex engine for logical file search.
//!
//! Compile keywords as byte patterns using the requested subset of ASCII, UTF-8, UTF-16LE,
//! UTF-16BE, and GBK. Combine those patterns in at most two Aho-Corasick automata and run
//! [`crate::core::search::keyword::keyword_regex`] in the same scan.
//!
//! - **Combined encoding paths.** Scan exact patterns and pure-ASCII case-insensitive patterns once
//!   each. The latter use the automaton's built-in ASCII folding and can include UTF-16 zero bytes.
//!   Non-ASCII patterns match exact encodings of whole-word case variants without folding GBK
//!   trails or UTF-16 high bytes. See [`super::keyword_literals`].
//! - **Chunked streaming.** Prepend the previous block's carry window, sized by
//!   [`MatcherSet::carry_len`], to the new block. Drop hits wholly inside carry because they were
//!   reported earlier. Keep hits crossing the boundary so they are reported once.
//! - **Range deduplication across encodings.** Multiple encodings can match the same start and
//!   length, such as ASCII and UTF-8 on a pure ASCII keyword. Keep the highest-priority
//!   [`SearchEncoding::ALL`] hit. A keyword and a regex matching the same interval remain distinct
//!   records.

use std::collections::HashSet;

use super::keyword_literals::LiteralMatchers;
pub use super::keyword_literals::MatchScratch;

/// One byte encoding for a keyword. See [`SearchEncoding::ALL`] for priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchEncoding {
    Ascii,
    Utf8,
    Utf16Le,
    Utf16Be,
    Gbk,
}

impl SearchEncoding {
    /// Encodings in priority order. Earlier encodings win when the same byte range matches multiple
    /// encodings.
    pub const ALL: [SearchEncoding; 5] = [
        SearchEncoding::Ascii,
        SearchEncoding::Utf8,
        SearchEncoding::Utf16Le,
        SearchEncoding::Utf16Be,
        SearchEncoding::Gbk,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Ascii => "ASCII",
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16LE",
            Self::Utf16Be => "UTF-16BE",
            Self::Gbk => "GBK",
        }
    }

    /// Parse ASCII, UTF-8, GBK, UTF-16LE, and UTF-16BE labels case-insensitively.
    pub fn from_label(label: &str) -> Option<Self> {
        match label.trim().to_ascii_lowercase().as_str() {
            "ascii" => Some(Self::Ascii),
            "utf-8" | "utf8" => Some(Self::Utf8),
            "utf-16le" | "utf16le" => Some(Self::Utf16Le),
            "utf-16be" | "utf16be" => Some(Self::Utf16Be),
            "gbk" => Some(Self::Gbk),
            _ => None,
        }
    }

    /// Encode text as bytes. The ASCII path reuses UTF-8 encoding, which is byte-exact after
    /// construction has filtered out non-ASCII keywords.
    pub fn encode(self, text: &str) -> Vec<u8> {
        match self {
            Self::Ascii | Self::Utf8 => encoding_rs::UTF_8.encode(text).0.into_owned(),
            Self::Utf16Le => utf16_bytes(text, true),
            Self::Utf16Be => utf16_bytes(text, false),
            Self::Gbk => encoding_rs::GBK.encode(text).0.into_owned(),
        }
    }

    /// Decode bytes for hit context or text regexes. Replace malformed sequences, including partial
    /// multibyte characters and broken UTF-16 surrogate pairs. Honor the selected encoding even if
    /// a block starts with FF FE or EF BB BF, so back-mapping from characters to byte offsets
    /// remains valid.
    pub fn decode_to_string(self, bytes: &[u8]) -> String {
        match self {
            Self::Ascii | Self::Utf8 => encoding_rs::UTF_8
                .decode_without_bom_handling(bytes)
                .0
                .into_owned(),
            Self::Utf16Le => decode_utf16_bytes(bytes, true),
            Self::Utf16Be => decode_utf16_bytes(bytes, false),
            Self::Gbk => encoding_rs::GBK
                .decode_without_bom_handling(bytes)
                .0
                .into_owned(),
        }
    }
}

/// Encode UTF-16 code units using the byte order selected by `little_endian`.
fn utf16_bytes(text: &str, little_endian: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        let bytes = if little_endian {
            unit.to_le_bytes()
        } else {
            unit.to_be_bytes()
        };
        out.extend_from_slice(&bytes);
    }
    out
}

/// Decode UTF-16 bytes, discarding an odd trailing byte and replacing malformed surrogate pairs
/// with U+FFFD.
fn decode_utf16_bytes(bytes: &[u8], little_endian: bool) -> String {
    let units = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            if little_endian {
                u16::from_le_bytes(*pair)
            } else {
                u16::from_be_bytes(*pair)
            }
        })
        .collect::<Vec<_>>();
    char::decode_utf16(units)
        .map(|result| result.unwrap_or('\u{FFFD}'))
        .collect()
}

/// One hit. `start` is relative to the combined carry and new block. The caller maps it to an
/// absolute file offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteHit {
    pub start: usize,
    pub len: usize,
    pub keyword_index: usize,
    pub encoding: SearchEncoding,
}

/// Opaque multi-encoding matcher for keywords and optional regexes. Hit pattern indexes list
/// deduplicated keywords first, followed by regexes.
pub struct MatcherSet {
    literals: LiteralMatchers,
    /// Regex matcher with pattern indexes following the keywords.
    regexes: Option<crate::core::search::keyword::keyword_regex::RegexMatcherSet>,
    /// Deduplicated keyword count and base index for regex hits.
    keyword_count: usize,
}

impl MatcherSet {
    /// Compatibility entry for all encodings and no regexes. Equivalent to
    /// `build_plan(keywords, &[], …, ALL)`.
    pub fn build(keywords: &[String], case_sensitive: bool) -> Self {
        let (set, failures) = build_matchers(keywords, &[], case_sensitive, &SearchEncoding::ALL);
        debug_assert!(failures.is_empty(), "no regexes → no compile failures");
        let _ = failures;
        set
    }

    /// Build a combined keyword and regex matcher for the selected encodings. Return collected
    /// regex compile errors so the caller can reject invalid input. Log a keyword automaton build
    /// failure as a warning and continue with the remaining paths.
    pub fn build_plan(
        keywords: &[String],
        regexes: &[String],
        case_sensitive: bool,
        encodings: &[SearchEncoding],
    ) -> Result<Self, String> {
        let (set, failures) = build_matchers(keywords, regexes, case_sensitive, encodings);
        if failures.is_empty() {
            Ok(set)
        } else {
            Err(failures.join("；"))
        }
    }

    /// Number of deduplicated keywords. For a hit, indexes at or above `keyword_count` refer to the
    /// regex list after subtracting that count.
    pub fn keyword_count(&self) -> usize {
        self.keyword_count
    }

    /// Whether the set has a regex channel.
    pub fn has_regexes(&self) -> bool {
        self.regexes.is_some()
    }

    /// Longest pattern in bytes among all automata, or zero when no patterns exist.
    pub fn max_pattern_len(&self) -> usize {
        self.literals.max_pattern_len
    }

    /// Streaming carry window. Keywords require `max_pattern_len - 1` bytes. Regexes use the fixed
    /// [`REGEX_CARRY_BYTES`] window because variable-length patterns lack a maximum.
    pub fn carry_len(&self) -> usize {
        let literal = self.max_pattern_len().saturating_sub(1);
        if self.regexes.is_some() {
            literal.max(crate::core::search::keyword::keyword_regex::REGEX_CARRY_BYTES)
        } else {
            literal
        }
    }

    /// Whether an all-zero buffer of at most `window` bytes can never hold a
    /// hit; if so, a caller need not hand such a window to the matcher. A
    /// keyword hit depends on the bytes alone: no hit in `window` zero bytes
    /// means none in fewer. A regex with positional assertions (`^`, `$`,
    /// `\b`, ...) also depends on where the buffer starts and ends, so a set
    /// with one always answers `false`.
    pub fn zero_windows_never_match(&self, window: usize) -> bool {
        if self
            .regexes
            .as_ref()
            .is_some_and(|regexes| regexes.position_dependent())
        {
            return false;
        }
        let zeros = vec![0u8; window];
        let mut hits = Vec::new();
        self.scan_chunk(&zeros, 0, &mut hits);
        hits.is_empty()
    }

    /// Scan carry and the new block together. `carry_len` counts bytes prepended. Drop hits ending
    /// at or before carry_len and keep hits that cross it. Deduplicate start and length across
    /// encodings in [`SearchEncoding::ALL`] order. The combined case-insensitive automaton matches
    /// ASCII case variants directly. Append regex hits after keyword hits without deduplicating
    /// between the two pattern kinds.
    pub fn scan_chunk(&self, buffer: &[u8], carry_len: usize, out: &mut Vec<ByteHit>) {
        self.scan_chunk_with(buffer, carry_len, out, &mut MatchScratch::default());
    }

    /// Like [`Self::scan_chunk`], but the caller reuses `scratch` for candidates and deduplication
    /// across chunks and small files.
    pub fn scan_chunk_with(
        &self,
        buffer: &[u8],
        carry_len: usize,
        out: &mut Vec<ByteHit>,
        scratch: &mut MatchScratch,
    ) {
        self.literals.scan(buffer, carry_len, out, scratch);
        if let Some(regexes) = &self.regexes {
            regexes.scan_chunk(buffer, carry_len, out);
        }
    }
}

/// Report summary counts in Debug output rather than internal automata or regex structures.
impl std::fmt::Debug for MatcherSet {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MatcherSet")
            .field("has_regexes", &self.regexes.is_some())
            .field("keyword_count", &self.keyword_count)
            .field("max_pattern_len", &self.max_pattern_len())
            .finish()
    }
}

/// Shared `MatcherSet` builder for `build` and `build_plan`. Return the matcher and regex compile
/// errors. Normalize and deduplicate encodings in [`SearchEncoding::ALL`] priority order. Use
/// combined automata for keyword byte variants and keep encoding-specific regex semantics.
fn build_matchers(
    keywords: &[String],
    regexes: &[String],
    case_sensitive: bool,
    encodings: &[SearchEncoding],
) -> (MatcherSet, Vec<String>) {
    let mut deduped: Vec<String> = Vec::new();
    let mut seen_keywords = HashSet::new();
    for keyword in keywords {
        if keyword.trim().is_empty() {
            continue;
        }
        if seen_keywords.insert(keyword.clone()) {
            deduped.push(keyword.clone());
        }
    }
    let mut deduped_regexes: Vec<String> = Vec::new();
    let mut seen_regexes = HashSet::new();
    for pattern in regexes {
        if pattern.trim().is_empty() {
            continue;
        }
        if seen_regexes.insert(pattern.clone()) {
            deduped_regexes.push(pattern.clone());
        }
    }
    let encodings = normalize_encodings(encodings);

    let literals = LiteralMatchers::build(&deduped, &encodings, case_sensitive);
    let regex_matchers = if deduped_regexes.is_empty() {
        None
    } else {
        let (set, failures) = crate::core::search::keyword::keyword_regex::RegexMatcherSet::build(
            &deduped_regexes,
            case_sensitive,
            &encodings,
            deduped.len(),
        );
        if !failures.is_empty() {
            return (empty_matcher_set(), failures);
        }
        if set.is_empty() {
            // No regex can be expressed in the selected encodings, such as ASCII-only search with
            // entirely non-ASCII patterns.
            tracing::warn!("keyword_search: regex matchers empty for selected encodings");
            None
        } else {
            Some(set)
        }
    };
    let keyword_count = deduped.len();
    (
        MatcherSet {
            literals,
            regexes: regex_matchers,
            keyword_count,
        },
        Vec::new(),
    )
}

/// Empty matcher placeholder used when every regex fails to compile. The caller will not use it
/// after receiving the error.
fn empty_matcher_set() -> MatcherSet {
    MatcherSet {
        literals: LiteralMatchers::default(),
        regexes: None,
        keyword_count: 0,
    }
}

/// Deduplicate and sort encodings by [`SearchEncoding::ALL`], which determines range deduplication.
/// An empty list selects all encodings.
fn normalize_encodings(encodings: &[SearchEncoding]) -> Vec<SearchEncoding> {
    if encodings.is_empty() {
        return SearchEncoding::ALL.to_vec();
    }
    SearchEncoding::ALL
        .iter()
        .copied()
        .filter(|encoding| encodings.contains(encoding))
        .collect()
}

#[cfg(test)]
#[path = "keyword_search_tests.rs"]
mod tests;
