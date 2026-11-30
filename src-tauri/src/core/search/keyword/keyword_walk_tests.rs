use aho_corasick::{AhoCorasickBuilder, AhoCorasickKind, MatchKind};

use super::*;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// `len` bytes drawn from `alphabet`.
fn random_bytes(state: &mut u64, alphabet: &[u8], len: usize) -> Vec<u8> {
    (0..len)
        .map(|_| alphabet[(next(state) % alphabet.len() as u64) as usize])
        .collect()
}

/// What the library's overlapping search reports past `report_after`:
/// `(end, pattern)` in its own order.
fn library_hits(
    patterns: &[Vec<u8>],
    folded: bool,
    buffer: &[u8],
    report_after: usize,
) -> Vec<(usize, usize)> {
    let automaton = AhoCorasickBuilder::new()
        .match_kind(MatchKind::Standard)
        .ascii_case_insensitive(folded)
        .kind(Some(AhoCorasickKind::DFA))
        .build(patterns)
        .expect("library automaton");
    automaton
        .find_overlapping_iter(buffer)
        .filter(|found| found.end() > report_after)
        .map(|found| (found.end(), found.pattern().as_usize()))
        .collect()
}

fn walk_hits(
    patterns: &[Vec<u8>],
    folded: bool,
    buffer: &[u8],
    report_after: usize,
    scratch: &mut WalkScratch,
) -> Vec<(usize, usize)> {
    let dfa = DFA::builder()
        .match_kind(MatchKind::Standard)
        .ascii_case_insensitive(folded)
        .prefilter(false)
        .build(patterns)
        .expect("dfa");
    let mut out = Vec::new();
    find_overlapping(&dfa, buffer, report_after, scratch, &mut out);
    out.into_iter()
        .map(|(end, pattern)| (end, pattern.as_usize()))
        .collect()
}

fn prefiltered_hits(
    patterns: &[Vec<u8>],
    folded: bool,
    buffer: &[u8],
    report_after: usize,
) -> Vec<(usize, usize)> {
    let dfa = DFA::builder()
        .match_kind(MatchKind::Standard)
        .ascii_case_insensitive(folded)
        .build(patterns)
        .expect("dfa");
    let mut out = Vec::new();
    find_overlapping_prefiltered(&dfa, buffer, report_after, &mut out);
    out.into_iter()
        .map(|(end, pattern)| (end, pattern.as_usize()))
        .collect()
}

#[test]
fn interleaved_walk_matches_the_library_search_hit_for_hit() {
    // Small alphabets make the patterns frequent and overlapping, so hits land
    // on every lane boundary and inside every warm-up stretch.
    let alphabets: [&[u8]; 4] = [b"ab", b"abc", b"aAbB", &[0, b'a', 0, b'b', b'c']];
    let lengths = [0, 1, 37, 1023, 1024, 1025, 4099, 20_003];
    let mut state = 0x1234_5678_9abc_def1u64;
    let mut scratch = WalkScratch::default();
    for round in 0..96 {
        let alphabet = alphabets[round % alphabets.len()];
        let folded = round % 2 == 1;
        let mut patterns: Vec<Vec<u8>> = Vec::new();
        for _ in 0..1 + next(&mut state) % 6 {
            let len = 1 + (next(&mut state) % 9) as usize;
            let pattern = random_bytes(&mut state, alphabet, len);
            if !patterns.contains(&pattern) {
                patterns.push(pattern);
            }
        }
        let len = lengths[(round / 2) % lengths.len()];
        let buffer = random_bytes(&mut state, alphabet, len);
        for report_after in [0, 1, len / 3, len.saturating_sub(1), len] {
            let expected = library_hits(&patterns, folded, &buffer, report_after);
            assert_eq!(
                walk_hits(&patterns, folded, &buffer, report_after, &mut scratch),
                expected,
                "round {round} patterns {patterns:?} len {len} report_after {report_after}"
            );
            assert_eq!(
                prefiltered_hits(&patterns, folded, &buffer, report_after),
                expected,
                "prefiltered, round {round} patterns {patterns:?} len {len} report_after {report_after}"
            );
        }
    }
}

#[test]
fn patterns_longer_than_a_lane_still_report_once() {
    // The warm-up stretch reaches back past the previous lane boundary.
    let pattern = vec![b'x'; 700];
    let mut buffer = vec![b'.'; 4096];
    buffer[900..1700].fill(b'x');
    let patterns = vec![pattern, b"x.".to_vec()];
    let mut scratch = WalkScratch::default();
    for report_after in [0, 1000, 1650, 4096] {
        assert_eq!(
            walk_hits(&patterns, false, &buffer, report_after, &mut scratch),
            library_hits(&patterns, false, &buffer, report_after),
            "report_after {report_after}"
        );
    }
    // The stretch scanned before `report_after` covers whole lanes: nothing
    // that ends inside it may be reported again.
    let short = &buffer[..2000];
    for report_after in [1500, 1620, 1650, 1699, 1700, 1701, 1999] {
        assert_eq!(
            walk_hits(&patterns, false, short, report_after, &mut scratch),
            library_hits(&patterns, false, short, report_after),
            "short buffer, report_after {report_after}"
        );
    }
}
