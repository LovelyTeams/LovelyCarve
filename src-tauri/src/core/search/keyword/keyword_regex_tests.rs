use super::*;
use crate::core::search::keyword::gbk_units::GbkUnits;

fn scan_all(set: &RegexMatcherSet, buffer: &[u8]) -> Vec<ByteHit> {
    let mut hits = Vec::new();
    set.scan_chunk(buffer, 0, &mut hits);
    hits
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

#[test]
fn ascii_regex_hits_raw_bytes() {
    let (set, failures) = RegexMatcherSet::build(
        &[r"pass\d+".to_string()],
        true,
        &SearchEncoding::ALL.to_vec(),
        3,
    );
    assert!(failures.is_empty(), "{failures:?}");
    let hits = scan_all(&set, b"login pass123 ok");
    // ASCII, UTF-8, and GBK agree on an all-ASCII buffer. Cross-encoding deduplication retains the
    // ASCII hit.
    assert_eq!(hits.len(), 1);
    assert!(hits
        .iter()
        .all(|hit| hit.start == 6 && hit.len == 7 && hit.keyword_index == 3));
    assert_eq!(hits[0].encoding, SearchEncoding::Ascii);
}

#[test]
fn ascii_pattern_builds_one_byte_regex_when_ascii_is_selected() {
    let (set, _) = RegexMatcherSet::build(
        &[r"pass\d+".to_string()],
        true,
        &[SearchEncoding::Ascii, SearchEncoding::Utf8],
        0,
    );
    assert_eq!(set.byte_matchers.len(), 1);
    let (set, _) =
        RegexMatcherSet::build(&[r"pass\d+".to_string()], true, &[SearchEncoding::Utf8], 0);
    assert_eq!(set.byte_matchers.len(), 1);
    assert_eq!(
        scan_all(&set, b"xx pass42")[0].encoding,
        SearchEncoding::Utf8
    );
}

#[test]
fn gbk_regex_maps_back_to_byte_offsets() {
    // Keep the GBK character class intact. Splitting encoded bytes would create a class of
    // individual bytes.
    let (set, failures) =
        RegexMatcherSet::build(&["密[码马]".to_string()], true, &[SearchEncoding::Gbk], 0);
    assert!(failures.is_empty(), "{failures:?}");
    let mut sample = Vec::new();
    sample.extend_from_slice(b"xx");
    sample.extend_from_slice(&SearchEncoding::Gbk.encode("密码"));
    sample.extend_from_slice(b"yy");
    let hits = scan_all(&set, &sample);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].start, 2);
    assert_eq!(hits[0].len, 4);
    assert_eq!(hits[0].encoding, SearchEncoding::Gbk);
}

#[test]
fn gbk_channel_ignores_a_leading_byte_order_mark() {
    // A block beginning with FF FE must still decode as GBK. BOM detection would break its
    // source-offset mapping. The FE lead consumes the following `x`, and decoding realigns at the
    // second one.
    let (set, failures) =
        RegexMatcherSet::build(&["密码".to_string()], true, &[SearchEncoding::Gbk], 0);
    assert!(failures.is_empty(), "{failures:?}");
    let mut sample = vec![0xFF, 0xFE, b'x', b'x'];
    sample.extend_from_slice(&SearchEncoding::Gbk.encode("密码"));
    let hits = scan_all(&set, &sample);
    assert_eq!(hits.len(), 1);
    assert_eq!((hits[0].start, hits[0].len), (4, 4));
}

#[test]
fn utf16_regex_maps_back_to_byte_offsets() {
    let (set, failures) = RegexMatcherSet::build(
        &[r"pass\w+".to_string()],
        true,
        &[SearchEncoding::Utf16Le],
        0,
    );
    assert!(failures.is_empty(), "{failures:?}");
    let mut sample = Vec::new();
    sample.extend_from_slice(&[b'!', 0x00]);
    for unit in "pass_word".encode_utf16() {
        sample.extend_from_slice(&unit.to_le_bytes());
    }
    let hits = scan_all(&set, &sample);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].start, 2);
    assert_eq!(hits[0].len, "pass_word".len() * 2);
    assert_eq!(hits[0].encoding, SearchEncoding::Utf16Le);
}

#[test]
fn case_insensitive_utf16_regex_passes_its_prefilter() {
    // Expand `(?i)` case variants into prefilter literals so mixed-case UTF-16 still matches.
    let (set, failures) = RegexMatcherSet::build(
        &[r"secret\d".to_string()],
        false,
        &[SearchEncoding::Utf16Be],
        0,
    );
    assert!(failures.is_empty(), "{failures:?}");
    assert!(set.text_groups[0].matchers[0].prefilter.is_some());
    let sample = SearchEncoding::Utf16Be.encode("..SeCrEt7..");
    let hits = scan_all(&set, &sample);
    assert_eq!(hits.len(), 1);
    assert_eq!((hits[0].start, hits[0].len), (4, 14));
}

#[test]
fn utf16_span_mapping_counts_surrogate_pairs() {
    // A supplementary character uses two UTF-16 code units, or four bytes. Map from decoded UTF-8
    // offsets, where a spans 0..1, the emoji spans 1..5, and b spans 5..6.
    let decoded = "a😀b密码";
    let spans = [(5usize, 6usize)]; // 「b」
    let mut emitted = Vec::new();
    map_char_spans(
        decoded,
        &spans,
        |ch| ch.len_utf16() * 2,
        |start, len| emitted.push((start, len)),
    );
    // a consumes two source bytes and the emoji four, so b starts at six and uses two bytes.
    assert_eq!(emitted, vec![(6, 2)]);
}

#[test]
fn gbk_span_mapping_counts_double_byte_chars() {
    // Decoded UTF-8 ranges: a is 0..1, the two CJK characters are 1..4 and 4..7, and b is 7..8.
    let decoded = "a密码b";
    let bytes = SearchEncoding::Gbk.encode(decoded);
    let spans = [(7usize, 8usize)]; // 「b」
    let mut emitted = Vec::new();
    let mut units = GbkUnits::new(&bytes);
    map_char_spans(
        decoded,
        &spans,
        |_| units.next().unwrap_or(1),
        |start, len| emitted.push((start, len)),
    );
    // a uses one source byte and the two CJK characters use two each. b therefore starts at five
    // and uses one byte.
    assert_eq!(emitted, vec![(5, 1)]);
}

#[test]
fn gbk_offsets_account_for_single_byte_euro_and_four_byte_sequences() {
    // GBK byte 0x80 emits the euro sign and bytes 81 30 81 30 emit U+0080. Assuming two source
    // bytes for every non-ASCII character misplaces subsequent hits and can map past the end.
    let (set, failures) =
        RegexMatcherSet::build(&["密码".to_string()], true, &[SearchEncoding::Gbk], 0);
    assert!(failures.is_empty(), "{failures:?}");
    let mut sample = vec![0x80, 0x80, 0x80, b'x', 0x81, 0x30, 0x81, 0x30];
    sample.extend_from_slice(&SearchEncoding::Gbk.encode("密码"));
    let hits = scan_all(&set, &sample);
    assert_eq!(hits.len(), 1);
    assert_eq!((hits[0].start, hits[0].len), (8, 4));
}

#[test]
fn carry_rule_drops_old_hits_keeps_straddling() {
    let (set, failures) =
        RegexMatcherSet::build(&["abcd".to_string()], true, &[SearchEncoding::Ascii], 0);
    assert!(failures.is_empty(), "{failures:?}");
    let buffer = b"xxabcdyy";
    // Hit [2,6) lies entirely in carry [0,6) and was reported by the previous block.
    let mut hits = Vec::new();
    set.scan_chunk(buffer, 6, &mut hits);
    assert!(hits.is_empty());

    // Hit [2,6) crosses the carry boundary at three. The previous block ended at three, so report
    // it here.
    let mut hits = Vec::new();
    set.scan_chunk(buffer, 3, &mut hits);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].start, 2);
}

#[test]
fn zero_length_matches_are_dropped() {
    let (set, failures) =
        RegexMatcherSet::build(&["a*".to_string()], true, &[SearchEncoding::Ascii], 0);
    assert!(failures.is_empty(), "{failures:?}");
    assert!(scan_all(&set, b"bbb").is_empty());
}

#[test]
fn invalid_regex_reported_once_per_pattern() {
    let (_, failures) = RegexMatcherSet::build(
        &["[unclosed".to_string()],
        true,
        &SearchEncoding::ALL.to_vec(),
        0,
    );
    assert_eq!(failures.len(), 1);
    assert!(failures[0].contains("[unclosed"));
}

#[test]
fn case_insensitive_flag_matches_any_case() {
    let (set, failures) =
        RegexMatcherSet::build(&["PASS".to_string()], false, &[SearchEncoding::Ascii], 0);
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(scan_all(&set, b"x pass y").len(), 1);
}

#[test]
fn required_literals_pick_the_most_selective_factor() {
    // A large class yields no usable literals. Choose the longer literal on either side.
    assert_eq!(
        required_literals("(?s)zqx[0-9]{3}jv"),
        Some(strings(&["zqx"]))
    );
    assert_eq!(
        required_literals(r"(?s)[a-z]+@[a-z]+\.com"),
        Some(strings(&[".com"]))
    );
    // Concatenate the alternation literals with the following literal.
    assert_eq!(
        required_literals("(?s)(foo|bar)baz"),
        Some(strings(&["foobaz", "barbaz"]))
    );
    // A required repetition can close the previous exact run and open the next one.
    assert_eq!(required_literals("(?s)ab+c"), Some(strings(&["bc"])));
    // A branch that can match empty cannot require a literal.
    assert_eq!(required_literals("(?s)a|b*"), None);
    assert_eq!(required_literals(r"(?s)\d{11}"), None);
}

#[test]
fn case_insensitive_literals_expand_case_variants() {
    let literals = required_literals("(?i)(?s)pass").expect("literals");
    // There are two variants each for p and a and three for each s, including long s (ſ), for 2 × 2
    // × 3 × 3 combinations.
    assert_eq!(literals.len(), 36);
    assert!(literals.contains(&"pass".to_string()));
    assert!(literals.contains(&"PaSs".to_string()));
    assert!(literals.contains(&"paſs".to_string()));
}

#[test]
fn encoded_prefilter_keeps_only_round_trippable_fragments() {
    // The UTF-16 prefilter looks for the literal's encoded bytes with interleaved zeroes.
    let utf16 = encoded_prefilter(&strings(&["zqx"]), SearchEncoding::Utf16Le).expect("utf16");
    assert!(utf16.is_match(&SearchEncoding::Utf16Le.encode("..zqx..")));
    assert!(!utf16.is_match(b"..zqx.."));
    // For GBK, keep the longest ASCII fragment of a non-ASCII literal. Skip prefiltering when no
    // ASCII fragment exists.
    let gbk = encoded_prefilter(&strings(&["paſs"]), SearchEncoding::Gbk).expect("gbk");
    assert!(gbk.is_match(b"xxpaxx"));
    assert!(encoded_prefilter(&strings(&["密码"]), SearchEncoding::Gbk).is_none());
    assert!(encoded_prefilter(&strings(&["ok", "密码"]), SearchEncoding::Gbk).is_none());
}

#[test]
fn longest_run_splits_on_rejected_chars() {
    let ascii: fn(char) -> bool = |ch| ch.is_ascii();
    assert_eq!(longest_run("ab密cde", ascii), "cde");
    assert_eq!(longest_run("密码", ascii), "");
    assert_eq!(longest_run("abc", ascii), "abc");
}
